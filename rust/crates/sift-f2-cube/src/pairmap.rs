//! Safe CSR member->scope-key pair-map algorithms: construction, binary-search
//! lookups, clustering heuristics, and sorted two-way pairmap diffing.

use core::cmp::Ordering;

pub const SCOPE_PP_AUTO_PCT: u32 = 75;
pub const SMETA_CLUSTERED_11: u32 = 1u32 << 3;
pub const SMETA_CLUSTERED_PP: u32 = 1u32 << 7;
pub const SCOPE_UNASSIGNED_KEY: i64 = i64::MIN;

/// A `(member, key)` pair.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MemberKeyPair {
    pub member: i64,
    pub key: i64,
}

/// Zero-copy trait allowing FFI `#[repr(C)]` pair structs to sort & build CSR in place.
pub trait PairLike: Copy {
    fn member(&self) -> i64;
    fn key(&self) -> i64;
}

impl PairLike for MemberKeyPair {
    #[inline]
    fn member(&self) -> i64 {
        self.member
    }

    #[inline]
    fn key(&self) -> i64 {
        self.key
    }
}

/// One member's contiguous pair span `[first, end)` inside a CSR pair map.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MemberSpan {
    pub id: i64,
    pub first: u64,
    pub end: u64,
}

/// Output of building an in-memory CSR pair map.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BuiltCsrPairMap {
    pub scope_keys: Vec<i64>,
    pub member_ids: Vec<i64>,
    pub offsets: Vec<u64>,
    pub key_ordinals: Vec<u32>,
}

#[inline]
pub fn pair_cmp<P: PairLike>(a: &P, b: &P) -> Ordering {
    a.member()
        .cmp(&b.member())
        .then_with(|| a.key().cmp(&b.key()))
}

#[inline]
pub fn pair_by_key<P: PairLike>(a: &P, b: &P) -> Ordering {
    a.key()
        .cmp(&b.key())
        .then_with(|| a.member().cmp(&b.member()))
}

/// Sorts `pairs` in place by `(member, key)`, optionally deduplicates exact pairs,
/// and constructs sorted unique `scope_keys` plus CSR `(member_ids, offsets, key_ordinals)`.
pub fn build_csr<P: PairLike>(pairs: &mut [P], multiset: bool) -> BuiltCsrPairMap {
    if pairs.is_empty() {
        return BuiltCsrPairMap {
            scope_keys: Vec::new(),
            member_ids: Vec::new(),
            offsets: vec![0],
            key_ordinals: Vec::new(),
        };
    }
    pairs.sort_unstable_by(pair_cmp);
    let mut m = 0usize;
    for i in 0..pairs.len() {
        if multiset || i == 0 || pair_cmp(&pairs[i - 1], &pairs[i]) != Ordering::Equal {
            pairs[m] = pairs[i];
            m += 1;
        }
    }
    let live = &pairs[..m];
    let mut scope_keys: Vec<i64> = live.iter().map(PairLike::key).collect();
    scope_keys.sort_unstable();
    scope_keys.dedup();

    let mut nmem = 0usize;
    for i in 0..live.len() {
        if i == 0 || live[i].member() != live[i - 1].member() {
            nmem += 1;
        }
    }
    let mut member_ids = Vec::with_capacity(nmem);
    let mut offsets = Vec::with_capacity(nmem + 1);
    let mut key_ordinals = Vec::with_capacity(live.len());
    for (i, p) in live.iter().enumerate() {
        if i == 0 || p.member() != live[i - 1].member() {
            member_ids.push(p.member());
            offsets.push(i as u64);
        }
        let ord = scope_keys
            .binary_search(&p.key())
            .map_or(u32::MAX, |v| v as u32);
        key_ordinals.push(ord);
    }
    offsets.push(live.len() as u64);
    BuiltCsrPairMap {
        scope_keys,
        member_ids,
        offsets,
        key_ordinals,
    }
}

/// Deduplicates and sorts `keys` in place, returning the unique count.
pub fn sort_dedup_keys(keys: &mut Vec<i64>) {
    keys.sort_unstable();
    keys.dedup();
}

/// Borrowed read-only view of an in-memory CSR pair map.
#[derive(Copy, Clone, Debug)]
pub struct CsrPairMapView<'a> {
    pub scope_keys: &'a [i64],
    pub member_ids: &'a [i64],
    pub offsets: &'a [u64],
    pub key_ordinals: &'a [u32],
}

impl<'a> CsrPairMapView<'a> {
    #[inline]
    pub fn nmembers(&self) -> u32 {
        self.member_ids.len() as u32
    }

    #[inline]
    pub fn member_at(&self, pos: u32) -> MemberSpan {
        let i = pos as usize;
        MemberSpan {
            id: self.member_ids[i],
            first: self.offsets[i],
            end: self.offsets[i + 1],
        }
    }

    #[inline]
    pub fn member_lower_bound(&self, member: i64) -> u32 {
        self.member_ids.partition_point(|&id| id < member) as u32
    }

    #[inline]
    pub fn key_ordinal(&self, key: i64) -> Option<u32> {
        self.scope_keys.binary_search(&key).ok().map(|v| v as u32)
    }

    #[inline]
    pub fn range_hits(&self, lo: i64, hi: i64) -> bool {
        let at = self.member_ids.partition_point(|&id| id < lo);
        at < self.member_ids.len() && self.member_ids[at] <= hi
    }

    /// Returns the first member owning more than one key, if any.
    pub fn first_multi(&self) -> Option<i64> {
        for i in 0..self.member_ids.len() {
            if self.offsets[i + 1] - self.offsets[i] > 1 {
                return Some(self.member_ids[i]);
            }
        }
        None
    }

    /// Percentage (`0..=100`) of members that own exactly one key (100 when empty).
    pub fn single_pct(&self) -> u32 {
        if self.member_ids.is_empty() {
            return 100;
        }
        let mut cnt = 0u64;
        for i in 0..self.member_ids.len() {
            if self.offsets[i + 1] - self.offsets[i] == 1 {
                cnt += 1;
            }
        }
        (cnt * 100 / (self.member_ids.len() as u64)) as u32
    }

    /// Returns whether any member has a repeated `(member, key)` entry.
    pub fn has_repeat(&self) -> bool {
        for i in 0..self.member_ids.len() {
            let a = self.offsets[i] as usize;
            let b = self.offsets[i + 1] as usize;
            for q in (a + 1)..b {
                if self.key_ordinals[q] == self.key_ordinals[q - 1] {
                    return true;
                }
            }
        }
        false
    }
}

/// Computes cluster flags from single-key percentage, repeat status, and multi-owner presence.
#[inline]
pub const fn cluster_flags_from_multi(has_multi: bool) -> u32 {
    if has_multi {
        SMETA_CLUSTERED_PP
    } else {
        SMETA_CLUSTERED_11
    }
}

/// Computes automatic clustering flags for a pair map.
#[inline]
pub const fn cluster_auto_flags(
    nmembers: u32,
    single_pct: u32,
    has_repeat: bool,
    has_multi: bool,
) -> u32 {
    if nmembers > 0 && single_pct >= SCOPE_PP_AUTO_PCT && !has_repeat {
        cluster_flags_from_multi(has_multi)
    } else {
        0
    }
}

/// Generic fallible pair-map reader used by safe two-way diffing (works for both
/// pure in-memory CSR slices and probe-backed FFI pair maps).
pub trait PairMapSource {
    type Error;

    fn nmembers(&self) -> u32;
    fn member_at(&self, pos: u32) -> Result<MemberSpan, Self::Error>;
    fn raw_key_at(&self, pos: u64) -> Result<i64, Self::Error>;
}

impl PairMapSource for CsrPairMapView<'_> {
    type Error = core::convert::Infallible;

    #[inline]
    fn nmembers(&self) -> u32 {
        self.member_ids.len() as u32
    }

    #[inline]
    fn member_at(&self, pos: u32) -> Result<MemberSpan, Self::Error> {
        Ok(CsrPairMapView::member_at(self, pos))
    }

    #[inline]
    fn raw_key_at(&self, pos: u64) -> Result<i64, Self::Error> {
        let ord = self.key_ordinals[pos as usize] as usize;
        Ok(self.scope_keys[ord])
    }
}

fn count_key_run<S: PairMapSource>(
    src: &S,
    pos: &mut u64,
    end: u64,
    key: i64,
) -> Result<u32, S::Error> {
    let mut cnt = 0u32;
    while *pos < end {
        let cur = src.raw_key_at(*pos)?;
        if cur != key {
            break;
        }
        cnt += 1;
        *pos += 1;
    }
    Ok(cnt)
}

fn diff_member_pair<S: PairMapSource>(
    a: &S,
    ia: u32,
    b: &S,
    ib: Option<u32>,
    out: &mut Vec<MemberKeyPair>,
) -> Result<(), S::Error> {
    let x = a.member_at(ia)?;
    let y = match ib {
        Some(idx) => b.member_at(idx)?,
        None => MemberSpan::default(),
    };
    let mut pa = x.first;
    let ea = x.end;
    let mut pb = y.first;
    let eb = y.end;
    while pa < ea || pb < eb {
        let ka = if pa < ea { a.raw_key_at(pa)? } else { 0 };
        let kb = if pb < eb { b.raw_key_at(pb)? } else { 0 };
        let key = if pb >= eb || (pa < ea && ka <= kb) {
            ka
        } else {
            kb
        };
        let ca = count_key_run(a, &mut pa, ea, key)?;
        let cb = count_key_run(b, &mut pb, eb, key)?;
        if ca != cb {
            out.push(MemberKeyPair { member: x.id, key });
        }
    }
    Ok(())
}

/// Computes the symmetric difference of two member-sorted pair maps `a` and `b`,
/// returning unique `(member, key)` pairs sorted by `(key, member)`.
pub fn diff_pair_maps<S: PairMapSource>(a: &S, b: &S) -> Result<Vec<MemberKeyPair>, S::Error> {
    let na = a.nmembers();
    let nb = b.nmembers();
    let mut i = 0u32;
    let mut j = 0u32;
    let mut out = Vec::new();
    while i < na || j < nb {
        if j == nb {
            diff_member_pair(a, i, b, None, &mut out)?;
            i += 1;
        } else if i == na {
            diff_member_pair(b, j, a, None, &mut out)?;
            j += 1;
        } else {
            let sa = a.member_at(i)?;
            let sb = b.member_at(j)?;
            match sa.id.cmp(&sb.id) {
                Ordering::Less => {
                    diff_member_pair(a, i, b, None, &mut out)?;
                    i += 1;
                }
                Ordering::Greater => {
                    diff_member_pair(b, j, a, None, &mut out)?;
                    j += 1;
                }
                Ordering::Equal => {
                    diff_member_pair(a, i, b, Some(j), &mut out)?;
                    i += 1;
                    j += 1;
                }
            }
        }
    }
    out.sort_unstable_by(pair_by_key);
    out.dedup();
    Ok(out)
}

/// Extracts sorted unique scope keys from key-sorted `pairs`.
pub fn unique_keys_from_sorted_pairs(pairs: &[MemberKeyPair]) -> Vec<i64> {
    let mut keys = Vec::new();
    for p in pairs {
        if keys.last() != Some(&p.key) {
            keys.push(p.key);
        }
    }
    keys
}

/// Groups key-sorted `pairs` into `(key, start_idx, count)` dirty-key spans.
pub fn group_pairs_by_key(pairs: &[MemberKeyPair]) -> Vec<(i64, usize, u32)> {
    let mut groups: Vec<(i64, usize, u32)> = Vec::new();
    for (i, p) in pairs.iter().enumerate() {
        if let Some(last) = groups.last_mut()
            && last.0 == p.key
        {
            last.2 += 1;
        } else {
            groups.push((p.key, i, 1));
        }
    }
    groups
}
