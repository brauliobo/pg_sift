//! Pure-Rust relation-id set mirroring PostgreSQL's `Relids` (`Bitmapset`).

use std::collections::BTreeSet;

/// Pure-Rust relation-id set mirroring PostgreSQL's `Relids` (`Bitmapset`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelSet {
    low: [u64; 4],
    high: BTreeSet<u32>,
}

impl RelSet {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn singleton(id: u32) -> Self {
        let mut s = Self::empty();
        s.insert(id);
        s
    }

    #[inline]
    pub fn insert(&mut self, id: u32) {
        if id < 256 {
            self.low[(id >> 6) as usize] |= 1u64 << (id & 63);
        } else {
            self.high.insert(id);
        }
    }

    #[inline]
    pub fn remove(&mut self, id: u32) {
        if id < 256 {
            self.low[(id >> 6) as usize] &= !(1u64 << (id & 63));
        } else {
            self.high.remove(&id);
        }
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        if id < 256 {
            ((self.low[(id >> 6) as usize] >> (id & 63)) & 1) != 0
        } else {
            self.high.contains(&id)
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.low == [0; 4] && self.high.is_empty()
    }

    pub fn len(&self) -> usize {
        self.high.len()
            + self
                .low
                .iter()
                .map(|w| w.count_ones() as usize)
                .sum::<usize>()
    }

    pub fn is_singleton(&self) -> bool {
        self.len() == 1
    }

    pub fn singleton_member(&self) -> Option<u32> {
        self.is_singleton().then(|| self.first_member()).flatten()
    }

    pub(crate) fn first_member(&self) -> Option<u32> {
        for (i, &w) in self.low.iter().enumerate() {
            if w != 0 {
                return Some((i as u32) * 64 + w.trailing_zeros());
            }
        }
        self.high.iter().next().copied()
    }

    pub(crate) fn union_with(&mut self, other: &Self) {
        for i in 0..4 {
            self.low[i] |= other.low[i];
        }
        self.high.extend(other.high.iter().copied());
    }

    pub(crate) fn del_members(&mut self, other: &Self) {
        for i in 0..4 {
            self.low[i] &= !other.low[i];
        }
        for id in &other.high {
            self.high.remove(id);
        }
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::empty();
        for i in 0..4 {
            out.low[i] = self.low[i] & other.low[i];
        }
        for &id in &self.high {
            if other.high.contains(&id) {
                out.high.insert(id);
            }
        }
        out
    }

    pub fn difference(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.del_members(other);
        out
    }

    #[inline]
    pub fn from_words(words: &[usize]) -> Self {
        let mut out = Self::empty();
        for (dst, &w) in out.low.iter_mut().zip(words.iter()) {
            *dst = w as u64;
        }
        if words.len() > 4 {
            for (wi, &word) in words[4..].iter().enumerate() {
                let mut w = word as u64;
                let base = ((wi + 4) as u32) * 64;
                while w != 0 {
                    let tz = w.trailing_zeros();
                    out.high.insert(base + tz);
                    w &= w - 1;
                }
            }
        }
        out
    }

    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        if ((self.low[0] & other.low[0])
            | (self.low[1] & other.low[1])
            | (self.low[2] & other.low[2])
            | (self.low[3] & other.low[3]))
            != 0
        {
            return true;
        }
        !self.high.is_empty()
            && !other.high.is_empty()
            && self.high.iter().any(|id| other.high.contains(id))
    }

    #[inline]
    pub fn is_subset(&self, other: &Self) -> bool {
        if ((self.low[0] & !other.low[0])
            | (self.low[1] & !other.low[1])
            | (self.low[2] & !other.low[2])
            | (self.low[3] & !other.low[3]))
            != 0
        {
            return false;
        }
        self.high.is_empty() || self.high.iter().all(|id| other.high.contains(id))
    }

    pub fn members(&self) -> sift_host::StackVec<u32, 16> {
        let mut out = sift_host::StackVec::with_capacity(self.len());
        for (i, &word) in self.low.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let tz = w.trailing_zeros();
                out.push((i as u32) * 64 + tz);
                w &= w - 1;
            }
        }
        for &id in &self.high {
            out.push(id);
        }
        out
    }
}
