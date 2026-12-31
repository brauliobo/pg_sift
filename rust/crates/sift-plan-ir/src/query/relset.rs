//! Sets of range-table indexes.

/// A set of range-table indexes. Equal sets compare and hash equal.
#[derive(Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct RelSet {
    low: u64,
    high: Vec<u64>,
}

const BITS: u32 = u64::BITS;

impl RelSet {
    pub fn single(rel: u32) -> Self {
        let mut set = Self::default();
        set.insert(rel);
        set
    }

    pub fn insert(&mut self, rel: u32) {
        let bit = 1 << (rel % BITS);
        match (rel / BITS) as usize {
            0 => self.low |= bit,
            word => {
                self.high.resize(self.high.len().max(word), 0);
                self.high[word - 1] |= bit;
            }
        }
    }

    pub fn contains(&self, rel: u32) -> bool {
        self.word((rel / BITS) as usize) & (1 << (rel % BITS)) != 0
    }

    pub fn is_empty(&self) -> bool {
        self.low == 0 && self.high.is_empty()
    }

    pub fn union_with(&mut self, other: &Self) {
        self.low |= other.low;
        self.high.resize(self.high.len().max(other.high.len()), 0);
        for (word, more) in self.high.iter_mut().zip(&other.high) {
            *word |= more;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..)
            .zip(self.words())
            .flat_map(|(i, w)| (0..BITS).filter(move |b| w & (1 << b) != 0).map(move |b| i * BITS + b))
    }

    fn word(&self, index: usize) -> u64 {
        match index {
            0 => self.low,
            _ => self.high.get(index - 1).copied().unwrap_or(0),
        }
    }

    fn words(&self) -> impl Iterator<Item = u64> + '_ {
        core::iter::once(self.low).chain(self.high.iter().copied())
    }
}

impl FromIterator<u32> for RelSet {
    fn from_iter<I: IntoIterator<Item = u32>>(rels: I) -> Self {
        let mut set = Self::default();
        rels.into_iter().for_each(|rel| set.insert(rel));
        set
    }
}
