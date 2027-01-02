//! Pure-Rust vacuum read-hold frame table and subtransaction rollback state
//! machine (`#![forbid(unsafe_code)]`).

pub const MAX_VACUUM_READ_HOLDS: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VacuumHoldKey {
    pub rel_id: u32,
    pub db_id: u32,
}

#[derive(Debug)]
struct VacuumHoldFrame {
    subxid: u32,
    is_pin: bool,
}

#[derive(Debug, Default)]
struct RelationReads {
    lock_rel: VacuumHoldKey,
    fence: u64,
    frames: Vec<VacuumHoldFrame>,
}

#[derive(Debug)]
pub struct HorizonHoldTable {
    holds: [RelationReads; MAX_VACUUM_READ_HOLDS],
    pub callbacks_registered: bool,
}

impl Default for HorizonHoldTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HorizonHoldTable {
    pub const fn new() -> Self {
        Self {
            holds: [const { RelationReads { lock_rel: VacuumHoldKey { rel_id: 0, db_id: 0 }, fence: 0, frames: Vec::new() } };
                MAX_VACUUM_READ_HOLDS],
            callbacks_registered: false,
        }
    }

    pub fn find(&mut self, lr: VacuumHoldKey, create: bool) -> Option<usize> {
        let mut free_slot = None;
        for i in 0..MAX_VACUUM_READ_HOLDS {
            if !self.holds[i].frames.is_empty() && self.holds[i].lock_rel == lr {
                return Some(i);
            }
            if self.holds[i].frames.is_empty() && free_slot.is_none() {
                free_slot = Some(i);
            }
        }
        if !create {
            return None;
        }
        let idx = free_slot?;
        self.holds[idx].lock_rel = lr;
        self.holds[idx].fence = 0;
        Some(idx)
    }

    /// Drops what the table still says about a relation whose lock is gone.
    pub fn forget(&mut self, lr: VacuumHoldKey) {
        if let Some(slot) = self.find(lr, false) {
            self.holds[slot].frames.clear();
        }
    }

    /// The slot for one more read, and whether that read needs a fence. `None` when the table is full.
    pub fn slot_for(&mut self, lr: VacuumHoldKey, pin: bool) -> Option<(usize, bool)> {
        let slot = self.find(lr, true)?;
        Some((slot, !pin && self.holds[slot].fence == 0))
    }

    /// Notes one more read. The first fence stays.
    pub fn enter(&mut self, slot: usize, subxid: u32, is_pin: bool, fence: u64) {
        let h = &mut self.holds[slot];
        if h.fence == 0 {
            h.fence = fence;
        }
        h.frames.push(VacuumHoldFrame { subxid, is_pin });
    }

    /// The fence when every read of the relation here has one.
    pub fn own_fence(&mut self, lr: VacuumHoldKey) -> Option<u64> {
        let slot = self.find(lr, false)?;
        let h = &self.holds[slot];
        (h.fence != 0 && !h.frames.iter().any(|frame| frame.is_pin)).then_some(h.fence)
    }

    pub fn clear_all(&mut self) {
        for h in &mut self.holds {
            *h = RelationReads::default();
        }
    }

    pub fn on_subxact(&mut self, is_abort: bool, my_subid: u32, parent_subid: u32) {
        for h in &mut self.holds {
            if is_abort {
                h.frames.retain(|frame| frame.subxid != my_subid);
            } else {
                for frame in &mut h.frames {
                    if frame.subxid == my_subid {
                        frame.subxid = parent_subid;
                    }
                }
            }
        }
    }

    pub fn release(&mut self, lr: VacuumHoldKey, prefer_pin: bool) {
        let Some(slot) = self.find(lr, false) else {
            return;
        };
        let frames = &mut self.holds[slot].frames;
        if prefer_pin && let Some(pin) = frames.iter().rposition(|frame| frame.is_pin) {
            frames.remove(pin);
        } else {
            frames.pop();
        }
    }
}
