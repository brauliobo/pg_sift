//! Pure-Rust vacuum read-hold frame table and subtransaction rollback state
//! machine (`#![forbid(unsafe_code)]`).

pub const MAX_VACUUM_READ_HOLDS: usize = 32;
pub const MAX_VACUUM_HOLD_FRAMES: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VacuumHoldKey {
    pub rel_id: u32,
    pub db_id: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VacuumHoldFrame {
    pub subxid: u32,
    pub is_pin: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VacuumReadHold {
    pub lock_rel: VacuumHoldKey,
    pub depth: u32,
    pub pin_depth: u32,
    pub fence: u64,
    pub nframes: usize,
    pub frames: [VacuumHoldFrame; MAX_VACUUM_HOLD_FRAMES],
}

#[derive(Debug)]
pub struct HorizonHoldTable {
    pub holds: [VacuumReadHold; MAX_VACUUM_READ_HOLDS],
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
            holds: [VacuumReadHold {
                lock_rel: VacuumHoldKey { rel_id: 0, db_id: 0 },
                depth: 0,
                pin_depth: 0,
                fence: 0,
                nframes: 0,
                frames: [VacuumHoldFrame { subxid: 0, is_pin: false }; MAX_VACUUM_HOLD_FRAMES],
            }; MAX_VACUUM_READ_HOLDS],
            callbacks_registered: false,
        }
    }

    pub fn find(&mut self, lr: VacuumHoldKey, create: bool) -> Option<usize> {
        let mut free_slot = None;
        for i in 0..MAX_VACUUM_READ_HOLDS {
            if self.holds[i].depth > 0 && self.holds[i].lock_rel == lr {
                return Some(i);
            }
            if self.holds[i].depth == 0 && free_slot.is_none() {
                free_slot = Some(i);
            }
        }
        if !create {
            return None;
        }
        let idx = free_slot?;
        self.holds[idx] = VacuumReadHold { lock_rel: lr, ..Default::default() };
        Some(idx)
    }

    /// Drops what the table still says about a relation whose lock is gone.
    pub fn forget(&mut self, lr: VacuumHoldKey) {
        if let Some(slot) = self.find(lr, false) {
            self.holds[slot] = VacuumReadHold::default();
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
        h.depth += 1;
        h.pin_depth += u32::from(is_pin);
        if h.nframes < MAX_VACUUM_HOLD_FRAMES {
            h.frames[h.nframes] = VacuumHoldFrame { subxid, is_pin };
            h.nframes += 1;
        }
    }

    /// The fence when every read of the relation here has one.
    pub fn own_fence(&mut self, lr: VacuumHoldKey) -> Option<u64> {
        let h = &self.holds[self.find(lr, false)?];
        (h.pin_depth == 0 && h.fence != 0).then_some(h.fence)
    }

    pub fn clear_all(&mut self) {
        for h in &mut self.holds {
            *h = VacuumReadHold::default();
        }
    }

    pub fn on_subxact(&mut self, is_abort: bool, my_subid: u32, parent_subid: u32) {
        if is_abort {
            for h in &mut self.holds {
                if h.depth == 0 {
                    continue;
                }
                let mut kept = 0usize;
                let limit = h.nframes.min(MAX_VACUUM_HOLD_FRAMES);
                for k in 0..limit {
                    if h.frames[k].subxid == my_subid {
                        if h.depth > 0 {
                            h.depth -= 1;
                        }
                        if h.frames[k].is_pin && h.pin_depth > 0 {
                            h.pin_depth -= 1;
                        }
                    } else if kept < MAX_VACUUM_HOLD_FRAMES {
                        h.frames[kept] = h.frames[k];
                        kept += 1;
                    }
                }
                h.nframes = kept;
                if h.depth == 0 {
                    *h = VacuumReadHold::default();
                }
            }
        } else {
            for h in &mut self.holds {
                if h.depth == 0 {
                    continue;
                }
                for k in 0..h.nframes.min(MAX_VACUUM_HOLD_FRAMES) {
                    if h.frames[k].subxid == my_subid {
                        h.frames[k].subxid = parent_subid;
                    }
                }
            }
        }
    }

    pub fn release(&mut self, lr: VacuumHoldKey, prefer_pin: bool) {
        let Some(slot) = self.find(lr, false) else {
            return;
        };
        let h = &mut self.holds[slot];
        if h.depth == 0 {
            return;
        }
        h.depth -= 1;
        if h.nframes > 0 {
            let mut idx = h.nframes - 1;
            if prefer_pin && h.pin_depth > 0 {
                for k in (1..=h.nframes).rev() {
                    if h.frames[k - 1].is_pin {
                        idx = k - 1;
                        break;
                    }
                }
            }
            if h.frames[idx].is_pin && h.pin_depth > 0 {
                h.pin_depth -= 1;
            }
            if idx + 1 < h.nframes {
                h.frames.copy_within((idx + 1)..h.nframes, idx);
            }
            h.nframes -= 1;
        } else if h.pin_depth > h.depth {
            h.pin_depth = h.depth;
        }
        if h.depth == 0 {
            *h = VacuumReadHold::default();
        }
    }
}
