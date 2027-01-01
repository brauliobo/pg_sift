//! One stripe of the directory of the locks that cover a whole table or a partition.

use super::esc::{PartEscEntry, SIFT_ESC_FLAG_ACTIVE, SIFT_ESC_FLAG_PREPARED};
use super::esc_state::{DirArg, DirOp};

/// What became of a change to the directory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DirOutcome {
    Done,
    /// The transaction has no such entry.
    Missing,
    /// There is no room for a new entry.
    Full,
}

/// The entries in use are the first `n`; a removed one leaves its place to the last.
#[derive(Debug)]
pub struct Directory<'a> {
    pub n: &'a mut u32,
    pub entries: &'a mut [PartEscEntry],
}

impl Directory<'_> {
    /// Changes the entry of the transaction and partition of `a`; `cap` limits how many there may be.
    pub fn apply(&mut self, op: DirOp, a: &DirArg, cap: u32) -> DirOutcome {
        let n = *self.n as usize;
        let is_mine = |e: &PartEscEntry| e.part_id == a.part_id && e.top_xid == a.top && e.locator == a.loc;
        let at = match self.entries[..n].iter().position(is_mine) {
            Some(at) => at,
            None if op != DirOp::Publish => return DirOutcome::Missing,
            None if *self.n >= cap || n == self.entries.len() => return DirOutcome::Full,
            None => {
                let (locator, part_id, top_xid) = (a.loc, a.part_id, a.top);
                let flags = SIFT_ESC_FLAG_ACTIVE;
                self.entries[n] = PartEscEntry { locator, part_id, top_xid, flags, ..PartEscEntry::default() };
                *self.n += 1;
                n
            }
        };
        let entry = &mut self.entries[at];
        match op {
            DirOp::Publish => (entry.mode, entry.sub_eff_xid, entry.subxid) = (a.mode as u8, a.cur, a.subxid),
            DirOp::Mode => entry.mode = a.mode as u8,
            DirOp::Retag => entry.subxid = a.subxid,
            DirOp::Prepared => entry.flags |= SIFT_ESC_FLAG_PREPARED,
            DirOp::Remove => self.remove(at),
        }
        DirOutcome::Done
    }

    /// Takes out the entries for which `goes` says so.
    pub fn drop_if(&mut self, goes: impl Fn(&PartEscEntry) -> bool) {
        for at in (0..*self.n as usize).rev() {
            if goes(&self.entries[at]) {
                self.remove(at);
            }
        }
    }

    fn remove(&mut self, at: usize) {
        *self.n -= 1;
        self.entries[at] = self.entries[*self.n as usize];
    }
}
