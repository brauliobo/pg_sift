#![forbid(unsafe_code)]

//! Decisions of a segment merge: the TID-order k-way walk over the inputs, which segments of a rewrite view are overlays
//! or overlap in the key, and whether scope segments already chain.

use sift_host::SiftError;

use crate::maint_pick::share_superblock;

/// The head of an input that has no rows left.
pub const NO_SUPERBLOCK: u32 = u32::MAX;

/// The inputs of a merge in TID order.
pub trait TidInputs {
    /// The superblock of the next rows of `input`, [`NO_SUPERBLOCK`] when it has none left.
    fn head(&mut self, input: usize) -> Result<u32, SiftError>;
    /// Moves the rows of `input` that lie in superblock `sb` into the merge window.
    fn take(&mut self, input: usize, sb: u32) -> Result<(), SiftError>;
    /// Writes the rows of the window, all of superblock `sb`.
    fn emit(&mut self, sb: u32) -> Result<(), SiftError>;
}

/// Writes the rows of `inputs` inputs, each in TID order, superblock by superblock.
pub fn merge_by_superblock<T: TidInputs>(source: &mut T, inputs: usize) -> Result<(), SiftError> {
    let mut heads = vec![NO_SUPERBLOCK; inputs];
    loop {
        for (input, head) in heads.iter_mut().enumerate() {
            *head = source.head(input)?;
        }
        let Some(sb) = heads
            .iter()
            .copied()
            .min()
            .filter(|&sb| sb != NO_SUPERBLOCK)
        else {
            return Ok(());
        };
        for (input, &head) in heads.iter().enumerate() {
            if head == sb {
                source.take(input, sb)?;
            }
        }
        source.emit(sb)?;
    }
}

/// The segments of a rewrite view, one entry of each slice per segment.
#[derive(Copy, Clone, Debug)]
pub struct ViewSegs<'a> {
    pub docs: &'a [u64],
    pub generation: &'a [u64],
    pub units: &'a [u32],
    pub spans: &'a [Vec<(u32, u32)>],
    pub by_tid: &'a [bool],
}

/// Marks in `over` each segment that holds a superblock another one holds with more rows per unit.
pub fn mark_overlays(segs: &ViewSegs<'_>, over: &mut [bool]) {
    for i in 0..over.len() {
        over[i] = over[i]
            || (0..over.len()).any(|j| {
                let di = segs.docs[i] * u64::from(segs.units[j]);
                let dj = segs.docs[j] * u64::from(segs.units[i]);
                j != i
                    && !segs.by_tid[j]
                    && (dj > di || (dj == di && segs.generation[j] > segs.generation[i]))
                    && share_superblock(&segs.spans[i], &segs.spans[j], 0)
            });
    }
}

/// Do the key ranges `a` and `b` share more than an end?
pub fn ranges_meet(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Keeps as overlays only the segments whose key range meets another's, and marks in `key_over` the partitions that meet
/// one another (none after a build). Returns how many those are.
pub fn mark_key_overlap(
    keys: &[(i64, i64)],
    partition: &[bool],
    after_build: bool,
    over: &mut [bool],
    key_over: &mut [bool],
) -> usize {
    for i in 0..keys.len() {
        let mut meets_partition = false;
        let mut meets = false;
        for j in (0..keys.len()).filter(|&j| j != i && ranges_meet(keys[i], keys[j])) {
            meets = true;
            meets_partition |= partition[j];
        }
        over[i] &= meets;
        key_over[i] |= !after_build && partition[i] && meets_partition;
    }
    key_over.iter().filter(|&&k| k).count()
}

/// Whether no two key ranges meet, and whether two of them are the same single key.
pub fn key_chain(keys: &[(i64, i64)]) -> (bool, bool) {
    let mut runs = false;
    for (i, &a) in keys.iter().enumerate() {
        for &b in &keys[i + 1..] {
            if ranges_meet(a, b) {
                return (false, runs);
            }
            runs |= a.0 == a.1 && a == b;
        }
    }
    (true, runs)
}
