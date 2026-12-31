//! VACUUM beside a session that takes a reused block and inserts into it: every order of their steps.

use sift_table_am::vm_plan::{SIFT_VM_LOCK_SLOTS, SIFT_VM_WORDS_PER_PAGE, VmGapRange};
use sift_table_am::vm_sweep::{
    VmMetaSnap, VmOrphanSeen, VmOrphanSweepState, VmPartDescInfo, VmPartitionSnap, VmSweepHost, VmVacuumOpts,
    vm_orphan_prep, vm_vacuum_opts,
};

const NEXT_VBLOCK: u64 = 200;
const REUSED: u32 = 50;
const NO_LEASE: u64 = u64::MAX;
const EARLIER_LEASE: u64 = 150;
const NEVER: usize = usize::MAX;
const FLAG_ORPHANS: u32 = 1 << 4;
const OLDEST: u64 = 1000;

/// When each step of the inserter happens: before the call of the host with that number.
#[derive(Clone, Copy, Debug)]
struct Steps {
    pop: usize,
    lease: usize,
    confirm: usize,
    write: usize,
    commit: usize,
    orphan_flag: usize,
}

const NO_STEPS: Steps =
    Steps { pop: NEVER, lease: NEVER, confirm: NEVER, write: NEVER, commit: NEVER, orphan_flag: NEVER };

struct Table {
    steps: Steps,
    calls: usize,
    seen: VmOrphanSeen,
    in_pool: bool,
    taken: bool,
    reserved: bool,
    lease: u64,
    written: bool,
    pop_gen: u64,
    flags: u32,
    listed: bool,
    reused_twice: bool,
    entry_removed: bool,
}

impl Table {
    fn new(steps: Steps, orphans: bool) -> Self {
        let seen = VmOrphanSeen { orphans: u32::from(orphans), swept: true, made: 1 };
        Self {
            steps,
            calls: 0,
            seen,
            in_pool: true,
            taken: false,
            reserved: false,
            lease: EARLIER_LEASE,
            written: false,
            pop_gen: 0,
            flags: 0,
            listed: false,
            reused_twice: false,
            entry_removed: false,
        }
    }

    fn step(&mut self) {
        let (now, at) = (self.calls, self.steps);
        self.calls += 1;
        if now == at.orphan_flag {
            self.flags |= FLAG_ORPHANS;
        }
        if now == at.pop && self.in_pool {
            (self.in_pool, self.taken, self.reserved) = (false, true, true);
            self.pop_gen += 1;
        }
        if !self.taken {
            return;
        }
        if now == at.lease {
            self.lease = self.lease.min(u64::from(REUSED));
        }
        self.reserved &= now != at.confirm;
        self.written |= now == at.write;
        if now == at.commit {
            self.lease = NO_LEASE;
        }
    }
}

fn part(part_id: u32, blocks: (u64, u64), max_xid: u64) -> VmPartDescInfo {
    let (tid_min, tid_max) = (blocks.0 << 16 | 1, blocks.1 << 16 | 291);
    VmPartDescInfo {
        tid_min,
        tid_max,
        max_xid,
        flags: u32::from(max_xid >= OLDEST),
        part_id,
        ..VmPartDescInfo::default()
    }
}

impl VmSweepHost for Table {
    type Err = ();

    fn vm_active(&mut self) -> Result<bool, ()> {
        self.step();
        Ok(true)
    }
    fn is_temp_or_recovery(&mut self) -> Result<bool, ()> {
        self.step();
        Ok(false)
    }
    fn step_spent(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn ttl_rearm_rocompat(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn recycle_gen(&mut self) -> Result<u64, ()> {
        self.step();
        Ok(self.pop_gen)
    }
    fn orphan_read(&mut self) -> Result<VmOrphanSeen, ()> {
        self.step();
        Ok(self.seen)
    }
    fn orphan_clear(&mut self, _seen: VmOrphanSeen) -> Result<bool, ()> {
        self.step();
        Ok(true)
    }
    fn mark_orphans(&mut self) -> Result<(), ()> {
        self.step();
        Ok(())
    }
    fn read_meta_snap(&mut self) -> Result<VmMetaSnap, ()> {
        self.step();
        Ok(VmMetaSnap {
            next_vblock: NEXT_VBLOCK,
            ro_compat_flags: 1 << 5,
            state_flags: self.flags,
            next_xid: OLDEST + 100,
            changes: [0; SIFT_VM_LOCK_SLOTS],
        })
    }
    fn recycle_drain_runs(&mut self) -> Result<(), ()> {
        self.step();
        self.in_pool = false;
        Ok(())
    }
    fn lease_floor(&mut self, limit: u64) -> Result<Option<u64>, ()> {
        self.step();
        Ok(Some(limit.min(self.lease)))
    }
    fn recycle_resv_floor(&mut self, floor: u64) -> Result<u64, ()> {
        self.step();
        Ok(if self.reserved { floor.min(u64::from(REUSED)) } else { floor })
    }
    fn lease_vblock_cursor(&mut self) -> Result<u64, ()> {
        self.step();
        Ok(NEXT_VBLOCK)
    }
    fn maint_budget_half(&mut self) -> Result<usize, ()> {
        Ok(1 << 20)
    }
    fn vacuum_delay_point(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn begin_partitions(&mut self) -> Result<(), ()> {
        self.step();
        self.listed = false;
        Ok(())
    }
    fn next_partition(&mut self) -> Result<Option<VmPartitionSnap>, ()> {
        if core::mem::replace(&mut self.listed, true) {
            return Ok(None);
        }
        let mut parts = vec![part(1, (0, 9), OLDEST - 1)];
        parts.extend(self.written.then(|| part(2, (REUSED.into(), REUSED.into()), OLDEST + 1)));
        Ok(Some(VmPartitionSnap { found: true, col_delta_ok: true, parts, ..VmPartitionSnap::default() }))
    }
    fn end_partitions(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn read_vm_page(
        &mut self,
        _base: u64,
        _vi: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
        _fr: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
    ) -> Result<(), ()> {
        self.step();
        Ok(())
    }
    fn scan_part_tids(
        &mut self,
        _part_handle: usize,
        part_id: u32,
        lo_vb: u64,
        hi_vb_excl: u64,
        cb: &mut dyn FnMut(u64),
    ) -> Result<(), ()> {
        assert_eq!(part_id, 1);
        (lo_vb..hi_vb_excl.min(10)).flat_map(|block| (1..=291).map(move |row| block << 16 | row)).for_each(cb);
        Ok(())
    }
    fn try_lock_stripes(&mut self, want_mask: u32, _changes: &[u64; SIFT_VM_LOCK_SLOTS]) -> Result<u32, ()> {
        self.step();
        Ok(want_mask)
    }
    fn apply_vm_set_and_unlock(
        &mut self,
        _base: u64,
        _flags: u8,
        _horizon: u32,
        _idx: &[u16],
        _bits: &[u64],
        _locked_mask: u32,
    ) -> Result<(), ()> {
        self.step();
        Ok(())
    }
    fn reap_indexes_tid_limit(&mut self) -> Result<u64, ()> {
        self.step();
        Ok(u64::MAX)
    }
    fn reap_indexes(&mut self, _limit: u64, sweep: &VmOrphanSweepState) -> Result<bool, ()> {
        self.step();
        self.entry_removed |= self.taken && sweep.is_reaped(REUSED, 1);
        Ok(true)
    }
    fn warn_incomplete(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn visibilitymap_count(&mut self) -> Result<(u32, u32), ()> {
        self.step();
        Ok((0, 0))
    }
    fn store_counts(&mut self, _: bool, _: u32, _: u32, _: u64, _: u32, _: u32) -> Result<(), ()> {
        self.step();
        Ok(())
    }
    fn recycle_sweep(&mut self, limit: u64, pop_gen_start: u64, occ: &[VmGapRange]) -> Result<(), ()> {
        self.step();
        let free = u64::from(REUSED) < limit.min(self.lease) && !occ.iter().any(|used| used.contains(REUSED));
        self.reused_twice |= self.taken && !self.reserved && self.pop_gen == pop_gen_start && free;
        Ok(())
    }
}

fn prepare(steps: Steps) -> Table {
    let mut table = Table::new(steps, true);
    let (_, prepared) = vm_orphan_prep(&mut table, OLDEST).unwrap();
    table.entry_removed = table.taken && prepared.is_some_and(|found| found.sweep.is_reaped(REUSED, 1));
    table
}

fn vacuum(steps: Steps, orphans: bool) -> Table {
    let mut table = Table::new(steps, orphans);
    let opts = VmVacuumOpts {
        oldest: OLDEST,
        freeze: OLDEST,
        already_swept: false,
        seen: VmOrphanSeen::default(),
        skip_indexes: false,
        keep_dead: false,
    };
    assert_eq!(vm_vacuum_opts(&mut table, 1, opts), Ok(true));
    table
}

fn assert_row_kept(table: &Table) {
    assert!(!table.entry_removed, "the index entry of the new row is removed: {:?}", table.steps);
    assert!(!table.reused_twice, "the block of the new row is offered again: {:?}", table.steps);
}

fn every_order(run: impl Fn(Steps) -> Table) {
    let calls = run(NO_STEPS).calls;
    for pop in 0..calls {
        for lease in pop..=calls {
            for confirm in lease..=calls {
                for write in confirm..=calls {
                    for commit in write..=calls {
                        assert_row_kept(&run(Steps { pop, lease, confirm, write, commit, orphan_flag: NEVER }));
                    }
                }
            }
        }
    }
}

#[test]
fn entries_without_a_row_exclude_a_block_being_reused() {
    every_order(prepare);
}

#[test]
fn a_sweep_of_the_indexes_keeps_the_entries_of_a_block_being_reused() {
    every_order(|steps| vacuum(steps, true));
}

#[test]
fn a_block_being_reused_is_not_offered_again() {
    every_order(|steps| vacuum(steps, false));
}

#[test]
fn a_sweep_asked_for_meanwhile_keeps_the_entries_of_a_block_being_reused() {
    let calls = vacuum(NO_STEPS, false).calls;
    for orphan_flag in 0..calls {
        for pop in 0..calls {
            assert_row_kept(&vacuum(Steps { pop, orphan_flag, ..NO_STEPS }, false));
        }
    }
}

#[test]
fn a_block_without_rows_is_swept() {
    let table = prepare(NO_STEPS);
    let (_, prepared) = vm_orphan_prep(&mut Table::new(NO_STEPS, true), OLDEST).unwrap();
    assert!(!table.taken && prepared.unwrap().sweep.is_reaped(REUSED, 1));
}
