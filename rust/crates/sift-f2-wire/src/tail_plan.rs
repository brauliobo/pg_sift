//! Which holders at the end of a file pin its high-water mark and where their
//! rewrite may go (`src/col/f2/portable.h`), from the extents alone.

use sift_abi::pg::BLCKSZ;

/// The share of the file that must trail a holder before it is relocated.
pub(crate) const RELOCATE_PCT: u32 = 10;
pub(crate) const PIECES_PCT: u32 = RELOCATE_PCT / 2;
pub(crate) const RELOC_MIN_BLOCKS: u64 = 256 * 1024 * 1024 / BLCKSZ as u64;

/// Whether a file's total reusable space justifies tail compaction.
pub const fn worth_shrinking(hw: u32, reusable: u64) -> bool {
    hw > 0
        && (reusable >= RELOC_MIN_BLOCKS
            || reusable.saturating_mul(100) >= (hw as u64) * (PIECES_PCT as u64))
}

/// What one holder of blocks spans (`SiftTailSpan`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Span {
    pub kind: u32,
    pub lo: u32,
    pub hi: u32,
    pub blocks: u64,
}

pub use sift_abi::ffi::CSiftExtent as Extent;

/// The holder to move first and the blocks its rewrite goes below (`SiftTailPick`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Pick {
    pub top: i32,
    pub run: i32,
    pub below_part: u32,
    pub below_cut: u32,
}

/// What a holder's stream moves in pieces: its extents, and its deletion vector.
#[derive(Copy, Clone, Debug, Default)]
pub struct Part<'a> {
    pub stream: &'a [Extent],
    pub meta_hi: u32,
    pub dv_hi: u32,
    pub dv_blocks: u32,
}

impl Part<'_> {
    /// The blocks a move below `cut` copies.
    pub(crate) fn move_blocks(&self, cut: u32) -> u64 {
        let stream: u64 = self
            .stream
            .iter()
            .filter_map(|e| {
                let end = u64::from(e.start) + u64::from(e.nblocks);
                (end > u64::from(cut)).then(|| end - u64::from(e.start.max(cut)))
            })
            .sum();
        stream + u64::from(if self.dv_hi > cut { self.dv_blocks } else { 0 })
    }
}

/// The holders that reach farthest, when they alone pin the mark and the free
/// extents hold them; `found` says whether moving them saves enough.
pub fn pick(span: &[Span], hw: u32, free_blocks: u64, min_gap: u32) -> (Pick, bool) {
    let mut out = Pick {
        top: -1,
        ..Pick::default()
    };
    let mut order: Vec<usize> = (0..span.len()).collect();
    sift_host::sort::sort_by_key(&mut order[..], |&i| core::cmp::Reverse(span[i].hi));
    let Some(&first) = order.first() else {
        return (out, false);
    };
    if span[first].hi == 0 || span[first].hi != hw {
        return (out, false);
    }
    let (mut blocks, mut lo, mut found) = (0u64, u32::MAX, false);
    for k in 1..=span.len() {
        if blocks > free_blocks || found {
            break;
        }
        let others = order.get(k).map_or(0, |&i| span[i].hi);
        let held = span[order[k - 1]];
        blocks += held.blocks;
        lo = lo.min(held.lo);
        found = blocks <= free_blocks
            && u64::from(hw - others) * 100 >= u64::from(hw) * u64::from(RELOCATE_PCT)
            && hw - others >= min_gap;
        out = Pick {
            top: first as i32,
            run: k as i32,
            below_part: others.max(lo),
            below_cut: hw - hw / 100 * RELOCATE_PCT,
        };
    }
    (out, found)
}

/// The lowest block the file can be cut at by copying, in pieces, what lies
/// above it into the free space: the cut, and whether it saves enough. `None`
/// when `require_end` and no holder reaches the mark.
pub fn pick_cut(
    span: &[Span],
    part: &[Part<'_>],
    hw: u32,
    require_end: bool,
    free_blocks: u64,
    min_gap: u32,
    from: u32,
) -> Option<(u32, bool)> {
    let mut lo = from;
    let mut holds_end = false;
    for (s, p) in span.iter().zip(part) {
        if p.stream.is_empty() && p.dv_blocks == 0 {
            lo = lo.max(s.hi);
        }
        holds_end |= s.hi == hw;
    }
    if require_end && !holds_end {
        return None;
    }
    let mut hi = hw;
    while lo < hi {
        let mid = lo.midpoint(hi);
        let mut moving = 0u64;
        for p in part {
            if moving > free_blocks {
                break;
            }
            moving += p.move_blocks(mid);
        }
        if moving > free_blocks {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut raised = true;
    while raised {
        raised = false;
        for p in part {
            if p.meta_hi > lo && p.move_blocks(lo) == 0 {
                lo = p.meta_hi;
                raised = true;
            }
        }
    }
    Some((lo, lo < hw && hw - lo >= min_gap))
}

const _: () = assert!(core::mem::size_of::<Span>() == 24);
