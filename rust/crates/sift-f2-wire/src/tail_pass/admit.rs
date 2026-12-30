//! How much of one partition list a locked window takes
//! (`src/col/f2/tail_collect.c`), counted in the page reads it costs.

use sift_abi::pg::INVALID_BLOCK_NUMBER;

/// What admission needs to know of one list (`SiftF2rsTailList`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct List {
    /// The parts of the partition.
    pub parts: u32,
    /// The parts read into the list.
    pub listed: i32,
    /// The highest block of the list's pages.
    pub highest: u32,
    /// The partition's tail page, `InvalidBlockNumber` when it has none.
    pub tail: u32,
    pub head_block: u32,
    /// The first part is a packed slot.
    pub head_packed: bool,
    /// The parts one list page holds.
    pub page_parts: u32,
}

impl List {
    /// A packed slot swap checkpoints a single-page list at the same root switch.
    pub fn packed_swap(&self, cut: u32) -> bool {
        self.parts == 1 && self.head_packed && self.head_block >= cut
    }

    /// A list longer than its checkpoint must be rewritten before it is split.
    pub fn needs_checkpoint(&self, pages: i32, cut: u32) -> bool {
        let checkpoint = self.parts.div_ceil(self.page_parts.max(1));
        i64::from(pages) > i64::from(checkpoint) && self.highest >= cut
    }

    fn pinned(&self, cut: u32) -> bool {
        self.highest >= cut || (self.tail != INVALID_BLOCK_NUMBER && self.tail >= cut)
    }
}

/// The window asking for a list: `offset` and `limit` are its cursor's, and a
/// streamed list holds only the parts from `offset` on.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Window {
    pub holders: i32,
    pub pages: i32,
    pub cut: u32,
    pub offset: i32,
    pub limit: i32,
    pub streamed: bool,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Admission {
    pub admitted: bool,
    /// The list is cut to `take` parts after `skip` of them.
    pub sliced: bool,
    pub take: i32,
    pub skip: i32,
    /// The cursor's next offset into this partition, 0 when it is done.
    pub offset: i32,
}

/// One lookup for the survey, two to verify a move, the commit's head and
/// chain, and up to two walks and an anchor read to rewrite the list itself.
fn move_reads(pages: i32) -> i32 {
    3 * pages + 1
}

/// Charges `left` page reads for what the window takes of the list.
pub fn admit(list: &List, window: &Window, left: &mut i32) -> Admission {
    let (total, avail) = if window.streamed {
        (list.parts.cast_signed(), list.listed)
    } else {
        (list.listed, list.listed - window.offset)
    };
    let kept = Admission {
        offset: window.offset,
        ..Admission::default()
    };
    let mut pages = window.pages;
    if list.packed_swap(window.cut) && (list.tail == INVALID_BLOCK_NUMBER || list.tail < window.cut)
    {
        *left -= 2 * pages + 1;
        return Admission {
            admitted: *left >= 0,
            ..kept
        };
    }
    if list.pinned(window.cut) {
        *left -= 2 * pages + 1;
    }
    let mut take = 0;
    for _ in 0..window.holders.min(avail) {
        if move_reads(pages) > *left {
            break;
        }
        *left -= move_reads(pages);
        take += 1;
        if total.cast_unsigned() > list.page_parts {
            pages += 1;
        }
    }
    if take == 0 && avail > 0 && window.holders == window.limit {
        (*left, take) = (0, 1);
    }
    if *left < 0 || (take == 0 && total > window.offset) {
        return kept;
    }
    let next = window.offset + take;
    Admission {
        admitted: true,
        sliced: true,
        take,
        skip: if window.streamed { 0 } else { window.offset },
        offset: if next < total { next } else { 0 },
    }
}
