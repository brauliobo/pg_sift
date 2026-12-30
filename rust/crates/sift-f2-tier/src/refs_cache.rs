//! Pure-Rust 8-slot LRU cache for tier directory part-reference slices (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
struct RefsCacheSlot<T> {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    dir_gen: u64,
    used: u64,
    refs: Vec<T>,
}

#[derive(Debug)]
pub struct TierRefsCache<T> {
    slots: [Option<RefsCacheSlot<T>>; 8],
    clock: u64,
}

impl<T> Default for TierRefsCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> TierRefsCache<T> {
    pub const fn new() -> Self {
        Self {
            slots: [None, None, None, None, None, None, None, None],
            clock: 0,
        }
    }

    pub fn find_match(
        &mut self,
        spc: u32,
        db: u32,
        rel: u32,
        dir_gen: u64,
        n: usize,
    ) -> Option<&[T]> {
        for slot in self.slots.iter_mut().flatten() {
            if slot.spc_oid == spc
                && slot.db_oid == db
                && slot.rel_number == rel
                && slot.dir_gen == dir_gen
                && slot.refs.len() == n
            {
                self.clock = self.clock.wrapping_add(1);
                slot.used = self.clock;
                return Some(&slot.refs);
            }
        }
        None
    }

    pub fn store(&mut self, spc: u32, db: u32, rel: u32, dir_gen: u64, refs: Vec<T>) -> &[T] {
        let mut victim = 0usize;
        let mut oldest = u64::MAX;
        for (i, slot) in self.slots.iter().enumerate() {
            match slot {
                Some(s) if s.spc_oid == spc && s.db_oid == db && s.rel_number == rel => {
                    victim = i;
                    break;
                }
                Some(s) => {
                    if s.used < oldest {
                        oldest = s.used;
                        victim = i;
                    }
                }
                None => {
                    if 0 < oldest {
                        oldest = 0;
                        victim = i;
                    }
                }
            }
        }
        self.clock = self.clock.wrapping_add(1);
        let used = self.clock;
        self.slots[victim] = Some(RefsCacheSlot {
            spc_oid: spc,
            db_oid: db,
            rel_number: rel,
            dir_gen,
            used,
            refs,
        });
        match self.slots[victim].as_ref() {
            Some(s) => &s.refs,
            None => &[],
        }
    }

    pub fn forget(&mut self, spc: u32, db: u32, rel: u32) {
        for slot in &mut self.slots {
            if let Some(s) = slot
                && s.spc_oid == spc
                && s.db_oid == db
                && s.rel_number == rel
            {
                *slot = None;
            }
        }
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.clock = 0;
    }
}
