//! Lookup of one row in a pending-delete chain too long to cache: each page keeps the range of
//! its row addresses in a segment tree, and only the pages whose range holds the row are read.

pub const PD_TID_MASK: u64 = (1 << 48) - 1;
pub const PD_TID_UPDATED: u64 = 1 << 63;
pub const PD_TID_SUCC: u64 = 1 << 62;
pub const PD_TID_RUN: u64 = 1 << 61;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

impl PendDelRec {
    fn key(&self) -> u64 {
        self.tid & PD_TID_MASK
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFault {
    Pair,
    Run,
    Count,
}

#[derive(Debug, Clone, Copy)]
struct PageRange {
    blk: u32,
    held: u16,
    lo: u64,
    hi: u64,
}

const EMPTY: PageRange = PageRange {
    blk: u32::MAX,
    held: 0,
    lo: u64::MAX,
    hi: 0,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The pair holds `count` records of the row: the delete, and the successor of an update.
    Found {
        pair: [PendDelRec; 2],
        count: usize,
    },
    /// Read the records of the block and hand them to [`PendingProbe::load`].
    Load {
        blk: u32,
        held: u16,
    },
    Done,
}

#[derive(Debug, Default)]
pub struct PendingProbe {
    leaves: Vec<PageRange>,
    tree: Vec<PageRange>,
    width: usize,
    node: usize,
    tid: u64,
    recs: Vec<PendDelRec>,
    at: usize,
    loaded: Option<u32>,
    loading: u32,
}

fn page_range(blk: u32, recs: &[PendDelRec], nrecs: u16) -> Result<PageRange, PageFault> {
    let held = recs.len();
    let mut range = PageRange {
        blk,
        held: u16::try_from(held).map_err(|_| PageFault::Count)?,
        ..EMPTY
    };
    let (mut i, mut count) = (0, 0u64);
    while i < held {
        let rec = recs[i];
        let paired = recs.get(i + 1).is_some_and(|r| r.tid & PD_TID_SUCC != 0);
        if rec.tid & PD_TID_UPDATED != 0 && !paired {
            return Err(PageFault::Pair);
        }
        let mut n = 1;
        if rec.tid & PD_TID_RUN != 0 {
            i += 1;
            let room = u64::from(nrecs).saturating_sub(count) / 2;
            n = recs.get(i).map_or(0, |r| u64::from(r.xmax));
            if n == 0 || n > room {
                return Err(PageFault::Run);
            }
            count += 2 * n;
        } else {
            count += 1;
        }
        if rec.tid & PD_TID_SUCC == 0 {
            range.lo = range.lo.min(rec.key());
            range.hi = range.hi.max(rec.key() + n - 1);
        }
        i += 1;
    }
    if count != u64::from(nrecs) {
        return Err(PageFault::Count);
    }
    Ok(range)
}

impl PendingProbe {
    /// Pages arrive in chain order from the head.
    pub fn push_page(
        &mut self,
        blk: u32,
        recs: &[PendDelRec],
        nrecs: u16,
    ) -> Result<(), PageFault> {
        self.leaves.push(page_range(blk, recs, nrecs)?);
        Ok(())
    }

    /// `reverse` chains run newest first; forward chains are flipped so lookups always do.
    pub fn seal(&mut self, reverse: bool) {
        self.width = self.leaves.len().next_power_of_two();
        self.tree = vec![EMPTY; 2 * self.width];
        if !reverse {
            self.leaves.reverse();
        }
        self.tree[self.width..self.width + self.leaves.len()].copy_from_slice(&self.leaves);
        self.leaves = Vec::new();
        for i in (1..self.width).rev() {
            let (a, b) = (self.tree[2 * i], self.tree[2 * i + 1]);
            self.tree[i] = PageRange {
                lo: a.lo.min(b.lo),
                hi: a.hi.max(b.hi),
                ..EMPTY
            };
        }
    }

    pub fn start(&mut self, tid: u64) {
        self.tid = tid & PD_TID_MASK;
        self.node = 1;
        self.at = 0;
    }

    pub fn load(&mut self, recs: &[PendDelRec]) {
        self.recs.clear();
        self.recs.extend_from_slice(recs);
        self.loaded = Some(self.loading);
        self.at = self.recs.len();
    }

    pub fn step(&mut self) -> Step {
        loop {
            if let Some(found) = self.scan_loaded() {
                return found;
            }
            let Some(range) = self.next_page() else {
                return Step::Done;
            };
            if self.loaded != Some(range.blk) {
                self.loading = range.blk;
                return Step::Load {
                    blk: range.blk,
                    held: range.held,
                };
            }
            self.at = usize::from(range.held);
        }
    }

    fn scan_loaded(&mut self) -> Option<Step> {
        while self.at > 0 {
            self.at -= 1;
            let rec = self.recs[self.at];
            let next = self.recs.get(self.at + 1).copied().unwrap_or_default();
            let run = rec.tid & PD_TID_RUN != 0;
            let len = if run { u64::from(next.xmax) } else { 1 };
            let offset = self.tid.wrapping_sub(rec.key());
            if rec.tid & PD_TID_SUCC != 0 || offset >= len {
                continue;
            }
            let mut pair = [PendDelRec::default(); 2];
            pair[0] = PendDelRec {
                tid: (rec.tid & !PD_TID_RUN) + offset,
                ..rec
            };
            let count = if rec.tid & PD_TID_UPDATED != 0 { 2 } else { 1 };
            if count == 2 {
                pair[1].tid = next.tid + offset;
            }
            return Some(Step::Found { pair, count });
        }
        None
    }

    fn next_page(&mut self) -> Option<PageRange> {
        while self.node != 0 {
            let range = self.tree[self.node];
            let hit = self.tid >= range.lo && self.tid <= range.hi;
            if hit && self.node < self.width {
                self.node *= 2;
                continue;
            }
            while self.node & 1 == 1 {
                self.node /= 2;
            }
            if self.node != 0 {
                self.node += 1;
            }
            if hit {
                return Some(range);
            }
        }
        None
    }
}
