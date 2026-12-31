//! Which input of a compaction gives the next granule: the one with the least lower bound of the rows still to be read.

/// The keys of the inputs, packed so that their bytes compare as the keys do.
#[derive(Clone, Debug, Default)]
pub struct MergeOrder<K> {
    bounds: Vec<K>,
    done: Vec<bool>,
}

impl<K: Copy + Ord> MergeOrder<K> {
    pub fn new(lower_bounds: impl IntoIterator<Item = K>) -> Self {
        let bounds: Vec<K> = lower_bounds.into_iter().collect();
        Self { done: vec![false; bounds.len()], bounds }
    }

    /// The input to read from, the first of equal ones, or `None` when all are done.
    #[must_use]
    pub fn next_input(&self) -> Option<usize> {
        (0..self.bounds.len()).filter(|&i| !self.done[i]).min_by_key(|&i| self.bounds[i])
    }

    /// Raises the bound of `input` to the greatest of the keys read from it.
    pub fn read(&mut self, input: usize, keys: &[K]) {
        self.bounds[input] = keys.iter().copied().fold(self.bounds[input], K::max);
    }

    /// Whether an input still to be read can have a row below one of `keys`.
    #[must_use]
    pub fn under(&self, keys: &[K]) -> bool {
        self.next_input().is_some_and(|i| keys.iter().any(|k| *k > self.bounds[i]))
    }

    pub fn set_done(&mut self, input: usize, done: bool) {
        self.done[input] = done;
    }
}

/// The inputs in the order of their lower bounds; equal ones keep their order.
#[must_use]
pub fn key_order<K: Ord>(lower_bounds: &[K]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lower_bounds.len()).collect();
    sift_host::sort::sort_by_key(&mut order, |&i| (&lower_bounds[i], i));
    order
}
