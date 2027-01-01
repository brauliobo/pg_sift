use crate::am::vac::sift_tbl_vacuum_tid_limit;
use crate::am::vm_clear_orphan::{CSiftVmOrphanSeen, sift_tbl_vm_orphan_clear, sift_tbl_vm_orphan_read};
use crate::am::vm_recycle::{CSiftVmClearRange, sift_tbl_vm_recycle_sweep};
use crate::am::vm_recycle::{sift_tbl_vm_recycle_drain_runs, sift_tbl_vm_recycle_gen, sift_tbl_vm_recycle_resv_floor};
use crate::host::{sift_f2_step_budget, sift_maint_step_spent, sift_r3_l0_pace_pay_try};
use crate::host::{
    sift_lease_vblock_cursor, sift_mem_budget_bytes, sift_rs_shm_tid_lease_floor, sift_ttl_rearm_rocompat,
};
use crate::leaf::vac::Partitions;
use crate::leaf::vac::row_id;
use crate::leaf::vm::{
    VmHostCtx, vm_lock_stripes, vm_meta, vm_read_page, vm_set_and_unlock, vm_store_try, vml_is_active,
    vml_is_temp_or_recovery,
};
use crate::leaf::{CSiftF2PgIo, rel_locator, vm_op};
use crate::types::sift_f2_pg_vac_delay_point_try;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::pg::vacuum::{VacuumIndexes, VacuumRel};
use sift_pg_base::pg::{PgError, guard};
use sift_pg_core::sys::common::CFullTransactionId;
use sift_table_am::cache_util_engine::F2OrphanBatch;
use sift_table_am::vm_plan::{SIFT_VM_WORDS_PER_PAGE, VmGapRange};
use sift_table_am::vm_sweep::{
    SIFT_VM_LOCK_SLOTS, VmMetaSnap, VmOrphanPrep, VmOrphanSeen, VmOrphanSweepState, VmPartitionSnap, VmSweepHost,
    VmVacuumOpts, vm_horizon_xid, vm_orphan_prep, vm_vacuum_opts,
};
use sift_table_f2::vm::state::VmDesiredMeta;
struct PgVmHost<'a, 'i> {
    table: VacuumRel<'a>,
    partitions: Option<Partitions>,
    ctx: VmHostCtx<'a>,
    indexes: Option<&'i mut VacuumIndexes<'a>>,
}
impl<'a, 'i> PgVmHost<'a, 'i> {
    fn new(rel: VacuumRel<'a>, indexes: Option<&'i mut VacuumIndexes<'a>>) -> Self {
        Self { table: rel, partitions: None, ctx: VmHostCtx::default(), indexes }
    }
}
impl VmSweepHost for PgVmHost<'_, '_> {
    type Err = PgError;
    fn vm_active(&mut self) -> Result<bool, Self::Err> {
        guard(|| vml_is_active(self.table.handle()))
    }
    fn is_temp_or_recovery(&mut self) -> Result<bool, Self::Err> {
        guard(|| vml_is_temp_or_recovery(self.table.handle()))
    }
    fn step_spent(&mut self) -> Result<bool, Self::Err> {
        guard(|| sift_maint_step_spent(sift_f2_step_budget()))
    }
    fn ttl_rearm_rocompat(&mut self) -> Result<(), Self::Err> {
        guard(|| unsafe { sift_ttl_rearm_rocompat(self.table.handle().as_ptr()) })?;
        Ok(())
    }
    fn recycle_gen(&mut self) -> Result<u64, Self::Err> {
        guard(|| sift_tbl_vm_recycle_gen(self.table.handle()))
    }
    fn orphan_read(&mut self) -> Result<VmOrphanSeen, Self::Err> {
        let s = guard(|| sift_tbl_vm_orphan_read(self.table.handle()))?;
        Ok(VmOrphanSeen { orphans: s.orphans, swept: s.swept, made: s.made })
    }
    fn orphan_clear(&mut self, seen: VmOrphanSeen) -> Result<bool, Self::Err> {
        let cs = CSiftVmOrphanSeen { orphans: seen.orphans, swept: seen.swept, made: seen.made };
        guard(|| sift_tbl_vm_orphan_clear(self.table.handle(), cs))
    }
    fn mark_orphans(&mut self) -> Result<(), Self::Err> {
        guard(|| {
            vm_store_try(
                self.table.handle(),
                VmDesiredMeta {
                    enable_vm: false,
                    counts: false,
                    all_visible: 0,
                    all_frozen: 0,
                    total: 0,
                    set_flags: 1 << 4,
                    clear_flags: 0,
                },
            )
        })??;
        Ok(())
    }
    fn read_meta_snap(&mut self) -> Result<VmMetaSnap, Self::Err> {
        Ok(guard(|| vm_meta(self.table.handle()))??)
    }
    fn recycle_drain_runs(&mut self) -> Result<(), Self::Err> {
        guard(|| sift_tbl_vm_recycle_drain_runs(self.table.handle()))
    }
    fn lease_floor(&mut self, limit: u64) -> Result<Option<u64>, Self::Err> {
        Ok(guard(|| sift_rs_shm_tid_lease_floor(&rel_locator(self.table.handle()), limit))??)
    }
    fn recycle_resv_floor(&mut self, mut floor: u64) -> Result<u64, Self::Err> {
        guard(|| sift_tbl_vm_recycle_resv_floor(self.table.handle(), &mut floor))?;
        Ok(floor)
    }
    fn lease_vblock_cursor(&mut self) -> Result<u64, Self::Err> {
        Ok(guard(|| sift_lease_vblock_cursor(&rel_locator(self.table.handle())))??)
    }
    fn maint_budget_half(&mut self) -> Result<usize, Self::Err> {
        guard(|| sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2))
    }
    fn vacuum_delay_point(&mut self) -> Result<(), Self::Err> {
        guard(|| unsafe { sift_pg_base::host_result!(sift_f2_pg_vac_delay_point_try()) })??;
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        sift_pg_base::pg::check_interrupts()?;
        Ok(())
    }
    fn begin_partitions(&mut self) -> Result<(), Self::Err> {
        self.ctx.begin();
        self.partitions = Some(Partitions::read(self.table)?);
        Ok(())
    }
    fn end_partitions(&mut self) -> Result<(), Self::Err> {
        self.partitions.take().map_or(Ok(()), Partitions::close)
    }
    fn next_partition(&mut self) -> Result<Option<VmPartitionSnap>, Self::Err> {
        let listed = self.partitions.as_mut().map_or(Ok(None), Partitions::next)?;
        let Some(entry) = listed else { return Ok(None) };
        Ok(Some(guard(|| self.ctx.partition(self.table.handle(), &entry))??))
    }
    fn read_vm_page(
        &mut self,
        base: u64,
        vi: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
        fr: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
    ) -> Result<(), Self::Err> {
        guard(|| vm_read_page(self.table.handle(), base, vi, fr))??;
        Ok(())
    }
    fn scan_part_tids(
        &mut self,
        part_handle: usize,
        part_id: u32,
        lo_vb: u64,
        hi_vb_excl: u64,
        cb: &mut dyn FnMut(u64),
    ) -> Result<(), Self::Err> {
        guard(|| self.ctx.scan(self.table.handle(), part_handle, part_id, lo_vb, hi_vb_excl, cb))??;
        Ok(())
    }
    fn try_lock_stripes(&mut self, want_mask: u32, changes: &[u64; SIFT_VM_LOCK_SLOTS]) -> Result<u32, Self::Err> {
        Ok(guard(|| vm_lock_stripes(self.table.handle(), want_mask, changes))??)
    }
    fn apply_vm_set_and_unlock(
        &mut self,
        base: u64,
        flags: u8,
        horizon: u32,
        idx: &[u16],
        bits: &[u64],
        locked_mask: u32,
    ) -> Result<(), Self::Err> {
        guard(|| vm_set_and_unlock(self.table.handle(), base, flags, horizon, idx, bits, locked_mask))??;
        Ok(())
    }
    fn reap_indexes_tid_limit(&mut self) -> Result<u64, Self::Err> {
        guard(|| {
            sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), self.indexes.as_ref().map_or(0, |idx| idx.len() as i32))
        })
    }
    fn reap_indexes(&mut self, limit: u64, sweep: &VmOrphanSweepState) -> Result<bool, Self::Err> {
        let Some(indexes) = &mut self.indexes else { return Ok(true) };
        let mut admitted = F2OrphanBatch::new(limit);
        let mut done = 0;
        for at in 0..indexes.len() {
            if sift_maint_step_spent(sift_f2_step_budget()) {
                break;
            }
            indexes.delete_rows(at, &mut |block, offset| {
                sweep.is_reaped(block, offset) && admitted.take(row_id(block, offset))
            })?;
            done = at + 1;
        }
        // SAFETY: the calling backend runs the VACUUM.
        guard(|| unsafe { sift_r3_l0_pace_pay_try() })??;
        Ok(done == indexes.len() && !admitted.deferred)
    }
    fn warn_incomplete(&mut self) -> Result<(), Self::Err> {
        guard(|| vm_op(&mut CSiftF2PgIo { p0: self.table.handle().as_ptr().cast(), a: 13, ..Default::default() }))??;
        Ok(())
    }
    fn visibilitymap_count(&mut self) -> Result<(u32, u32), Self::Err> {
        let mut io = CSiftF2PgIo { p0: self.table.handle().as_ptr().cast(), a: 11, ..Default::default() };
        guard(|| vm_op(&mut io))??;
        Ok((io.u2 as u32, (io.u2 >> 32) as u32))
    }
    fn store_counts(
        &mut self,
        counts: bool,
        all_visible: u32,
        all_frozen: u32,
        total: u64,
        set_flags: u32,
        clear_flags: u32,
    ) -> Result<(), Self::Err> {
        guard(|| {
            vm_store_try(
                self.table.handle(),
                VmDesiredMeta {
                    enable_vm: counts,
                    counts: true,
                    all_visible,
                    all_frozen,
                    total,
                    set_flags,
                    clear_flags,
                },
            )
        })??;
        Ok(())
    }
    fn recycle_sweep(&mut self, limit: u64, pop_gen_start: u64, occ: &[VmGapRange]) -> Result<(), Self::Err> {
        let ranges: Vec<_> = occ.iter().map(|r| CSiftVmClearRange { lo: r.lo, hi: r.hi }).collect();
        guard(|| sift_tbl_vm_recycle_sweep(self.table.handle(), limit, pop_gen_start, &ranges))??;
        Ok(())
    }
}
pub extern "C" fn sift_vm_horizon_xid(fx: CFullTransactionId, next: CFullTransactionId) -> u32 {
    vm_horizon_xid(fx.value, next.value)
}
/// Finds the index entries that may point to no row, as they were when `VmOrphanSeen` was read.
pub fn orphan_prep(rel: VacuumRel<'_>, oldest: u64) -> Result<(VmOrphanSeen, Option<VmOrphanPrep>), PgError> {
    vm_orphan_prep(&mut PgVmHost::new(rel, None), oldest)
}
/// Marks the pages whose rows everyone sees. Returns whether no index entry without a row is left.
pub fn vacuum_map<'a>(
    rel: VacuumRel<'a>,
    indexes: &mut VacuumIndexes<'a>,
    opts: VmVacuumOpts,
) -> Result<bool, PgError> {
    let nindexes = indexes.len();
    let mut host = PgVmHost::new(rel, Some(indexes));
    vm_vacuum_opts(&mut host, nindexes, opts)
}
