//! Visibility Map clear-batch tracker & metapage helpers (`src/table/f2/vm/{clear,meta}.c`).

/// Inclusive virtual-block range (`SiftVmClearRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct VmClearRange {
    pub lo: u32,
    pub hi: u32,
}

impl VmClearRange {
    #[inline]
    pub const fn new(lo: u32, hi: u32) -> Self {
        Self { lo, hi }
    }

    #[inline]
    pub const fn contains(self, vblock: u32) -> bool {
        vblock >= self.lo && vblock <= self.hi
    }
}

pub const SIFT_VM_BLOCKS_PER_WORD: u32 = 32;

/// Sorts and merges overlapping or adjacent `VmClearRange` entries in place,
/// returning the merged length.
pub fn vm_merge_ranges(ranges: &mut [VmClearRange]) -> usize {
    if ranges.is_empty() {
        return 0;
    }
    sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.lo);
    let mut merged = 1usize;
    for i in 1..ranges.len() {
        if u64::from(ranges[i].lo) <= u64::from(ranges[merged - 1].hi) + 1 {
            ranges[merged - 1].hi = ranges[merged - 1].hi.max(ranges[i].hi);
        } else {
            ranges[merged] = ranges[i];
            merged += 1;
        }
    }
    merged
}

#[derive(Copy, Clone, Debug, Default)]
struct VmClearBatch {
    locator: sift_shm::RelFileLocator,
    xid: u64,
    base: u32,
    cleared: u32,
}

/// Per-backend VM stripe lock and 32-vblock clear-batch tracker (`vm/clear.c`).
#[derive(Default, Debug)]
pub struct VmClearTracker {
    batch: VmClearBatch,
    locked: Vec<(sift_shm::RelFileLocator, u32)>,
}

impl VmClearTracker {
    pub fn record_locked(&mut self, loc: sift_shm::RelFileLocator, stripe: u32) -> bool {
        let bit = 1u32 << (stripe & 31);
        for (l, mask) in &mut self.locked {
            if *l == loc {
                if (*mask & bit) != 0 {
                    return false;
                }
                *mask |= bit;
                return true;
            }
        }
        self.locked.push((loc, bit));
        true
    }

    pub fn invalidate_batch(&mut self) {
        self.batch.cleared = 0;
    }

    pub fn batch_hit(&mut self, loc: sift_shm::RelFileLocator, xid: u64, vblock: u32) -> bool {
        let base = vblock - (vblock % SIFT_VM_BLOCKS_PER_WORD);
        let bit = 1u32 << (vblock - base);
        if self.batch.xid != xid || self.batch.locator != loc || self.batch.base != base {
            self.batch = VmClearBatch {
                locator: loc,
                xid,
                base,
                cleared: 0,
            };
        }
        (self.batch.cleared & bit) != 0
    }

    pub fn batch_mark(&mut self, vblock: u32) {
        let base = vblock - (vblock % SIFT_VM_BLOCKS_PER_WORD);
        let bit = 1u32 << (vblock - base);
        self.batch.cleared |= bit;
    }

    pub fn take_release_snapshot(
        &mut self,
        is_top_level: bool,
    ) -> Vec<(sift_shm::RelFileLocator, u32)> {
        self.batch.cleared = 0;
        if is_top_level {
            core::mem::take(&mut self.locked)
        } else {
            self.locked.clone()
        }
    }
}

/// Computes the 64-bit hash key for the VM orphan counter table (`orphan_count.c`).
#[inline]
pub const fn vm_orphan_hash(db: u32, rel: u32) -> u64 {
    sift_shm::fmix64(((db as u64) << 32) | (rel as u64))
}

#[derive(Copy, Clone, Debug)]
pub struct VmStoredMeta {
    pub ro_compat_flags: u64,
    pub rocompat_table_vm: u64,
    pub state_flags: u32,
    pub all_vis: u32,
    pub all_frz: u32,
    pub total: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct VmDesiredMeta {
    pub enable_vm: bool,
    pub counts: bool,
    pub all_visible: u32,
    pub all_frozen: u32,
    pub total: u64,
    pub set_flags: u32,
    pub clear_flags: u32,
}
/// Returns true if the metapage already stores the requested VM flags and counts (`meta.c`).
#[inline]
pub const fn vm_counts_stored(cur: VmStoredMeta, want: VmDesiredMeta) -> bool {
    (!want.enable_vm || (cur.ro_compat_flags & cur.rocompat_table_vm) != 0)
        && (cur.state_flags & want.set_flags) == want.set_flags
        && (cur.state_flags & want.clear_flags) == 0
        && (!want.counts
            || (cur.all_vis == want.all_visible
                && cur.all_frz == want.all_frozen
                && cur.total == want.total))
}
