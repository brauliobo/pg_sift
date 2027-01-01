use core::cmp::Reverse;
use core::mem::size_of;

use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;

use super::{DEL_BYTES, STAGE_CHUNK_BYTES, STAGE_CHUNK_ROWS};
use crate::rows::Layout;
use crate::wire::SIFT_BOUND_BYTES;

/// Most files over which the parts of a build spill.
pub const MAX_BUCKETS: usize = 64;
/// Most slices in memory that one merge reads when the budget asks for fewer.
pub const FANIN_CAP: usize = 64;

/// The least that is counted for a cursor.
const CURSOR_MIN: usize = 24 * 1024;
/// The least fan-in for slices in files.
const SPILLED_FANIN: usize = 16;

/// The order in which the parts of a build merge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claims {
    pub order: Vec<u32>,
    /// The parts whose slices spill to each bucket.
    pub of_bucket: [u32; MAX_BUCKETS],
}

/// Takes the parts bucket by bucket, the heaviest first and in it the heaviest part first, so that the files of the
/// heavy buckets go away early. Part `p` spills to bucket `p % buckets`.
pub fn claim_order(weights: &[u64], buckets: usize) -> Claims {
    let mut bucket_weight = [0u64; MAX_BUCKETS];
    let mut of_bucket = [0; MAX_BUCKETS];
    for (part, &weight) in weights.iter().enumerate() {
        bucket_weight[part % buckets] += weight;
        of_bucket[part % buckets] += 1;
    }
    let mut order: Vec<u32> = (0..weights.len() as u32).collect();
    order.sort_by_key(|&part| {
        let bucket = part as usize % buckets;
        (Reverse(bucket_weight[bucket]), bucket, Reverse(weights[part as usize]))
    });
    Claims { order, of_bucket }
}

/// The rows, the deleted ones among them, and the unpacked bytes of a slice.
#[derive(Copy, Clone, Debug, Default)]
pub struct SliceSize {
    pub rows: usize,
    pub dels: usize,
    pub raw: usize,
}

/// The memory that a cursor over a slice of this size takes at most.
pub fn cursor_bytes(layout: &Layout, size: SliceSize) -> usize {
    let (rows, raw) = (size.rows.min(STAGE_CHUNK_ROWS), size.raw.min(STAGE_CHUNK_BYTES));
    let aligned = |bytes: usize| bytes.next_multiple_of(8);
    let column = aligned((rows + 1) * 4) + aligned(rows * 24) + 64;
    let elems = if layout.groups().is_empty() { 0 } else { raw * 2 };
    let shared = aligned(rows * SIFT_BOUND_BYTES) + aligned(rows * size_of::<u64>()) + 2 * aligned(rows * 4);
    let dels = aligned(size.dels.min(rows) * DEL_BYTES);
    raw + shared + dels + layout.ncols() * (80 + column) + elems + 512 + BLCKSZ
}

/// How many slices one merge reads: as many as `budget` holds cursors of their mean size, and never fewer than a
/// floor that is higher for slices in memory, `resident_cap`.
pub fn merge_fanin(
    budget: usize,
    cursors: impl ExactSizeIterator<Item = usize>,
    any_spilled: bool,
    resident_cap: usize,
) -> usize {
    let slices = cursors.len();
    let mean = (cursors.sum::<usize>() / slices.max(1)).max(CURSOR_MIN);
    (budget / mean).max(if any_spilled { SPILLED_FANIN } else { resident_cap }).min(slices)
}

/// How many of the cursors of a merge of `slices` open their file for themselves; the others share handles.
pub fn own_files(budget: usize, slices: usize, safe_files: usize) -> usize {
    let most = (safe_files / 2).max(1).min((budget / (32 * 1024)).max(16));
    slices.max(1).min(most)
}

/// Merges slices into longer ones, which it writes to one of two files in turn.
pub trait Reducer {
    type Slice: Copy;
    /// How many of these slices, some of them in files, one merge can read.
    fn fanin(&self, slices: &[Self::Slice]) -> usize;
    /// Hears that a pass begins, which writes to `file`; no slice that is left lies there.
    fn begin_pass(&mut self, file: usize);
    /// Writes the rows of `slices` as one slice behind those that `file` has.
    fn merge(&mut self, slices: &[Self::Slice], file: usize) -> Result<Self::Slice, SiftError>;
    /// Whether an earlier pass wrote `slice` to `file`.
    fn is_in(&self, slice: &Self::Slice, file: usize) -> bool;
}

/// Merges `slices` until one merge can read all that are left.
pub fn reduce<R: Reducer>(by: &mut R, slices: &mut Vec<R::Slice>, mut fanin: usize) -> Result<(), SiftError> {
    let mut file = 0;
    while slices.len() > fanin {
        let count = slices.len();
        let merged = if count < 2 * fanin { count - fanin + 1 } else { count };
        by.begin_pass(file);
        let mut left = 0;
        for from in (0..merged).step_by(fanin).chain(merged..count) {
            let some = if from < merged { fanin.min(merged - from) } else { 1 };
            slices[left] = if some == 1 { slices[from] } else { by.merge(&slices[from..from + some], file)? };
            left += 1;
        }
        slices.truncate(left);
        fanin = fanin.min(by.fanin(slices));
        if left > fanin {
            for at in 0..left {
                if by.is_in(&slices[at], 1 - file) {
                    slices[at] = by.merge(&[slices[at]], file)?;
                }
            }
        }
        file = 1 - file;
    }
    Ok(())
}
