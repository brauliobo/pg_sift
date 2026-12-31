//! Brings one partition into its best form: seals and freezes parts, rewrites the ones that need it, and drops what
//! no transaction can see any more.

use super::dead::DeadRowRule;
use super::source::HorizonCache;
use super::stage::Stage;
use super::{
    Partitions, RewriteRule, VacuumTable, has_column_updates, maintenance_memory, pace_pay, rewrite_memory, step_spent,
};
use crate::cd::fold::sift_rs_col_delta_fold_gens;
use crate::common::SIFT_PART_COMPACT;
use crate::host::{
    sift_compact_plan_rewrites_cut, sift_f2_vac_can_rewrite, sift_f2_vac_compact_group, sift_f2_vac_output_budget,
    sift_f2_vac_settle_or_seal_parts, sift_f2d_read_next_fxid, sift_part_lock_acquire, sift_part_lock_release,
    sift_r3_host_in_parallel_mode, sift_r3_host_maint_is_autovacuum,
};
use crate::leaf::cd_fold::cd_phase_visit;
use crate::leaf::ddl::ddl_flush_all_slabs_try;
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::vm_oldest_xid;
use crate::types::CSiftCompactResult;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;
use sift_pg_base::abi::consts::EXCLUSIVE_LOCK;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::vacuum::{VacuumRel, vacuum_delay};
use sift_pg_base::pg::{PgError, check_interrupts, guard};
use sift_table_am::ddl_vac_engine::{VacPartInput, plan_compact_chunks};
use sift_table_am::f2_vac_orch::{F2VacSettleHost, SettlePartsList, run_vac_settle, run_vac_stage};

/// Which rows VACUUM may drop and which it freezes, as full transaction ids.
#[derive(Clone, Copy, Debug)]
pub struct SettleLimits {
    /// Older deletes are visible to everyone, also on a standby.
    pub horizon: u64,
    /// The same without the standbys.
    pub raw: u64,
    /// Parts with an older transaction are rewritten.
    pub target: u64,
    pub aggressive: bool,
}

/// Settles one partition, and takes what it writes from `left`. Returns whether work was left for later.
pub fn settle(
    table: VacuumTable<'_>,
    candidate: &SiftPartitionEntry,
    limits: SettleLimits,
    dead: DeadRowRule,
    left: &mut u64,
) -> Result<bool, PgError> {
    run_vac_settle(&mut Settle { table, candidate, limits, dead, found: None }, dead.keeps(), left)
}

struct Settle<'a, 's> {
    table: VacuumTable<'a>,
    candidate: &'s SiftPartitionEntry,
    limits: SettleLimits,
    dead: DeadRowRule,
    found: Option<(SiftPartitionEntry, Vec<SiftPartDesc>)>,
}

impl Settle<'_, '_> {
    /// Seals all parts, or only settles and seals the ones named.
    fn seal(&self, entry: &SiftPartitionEntry, only: Option<&[u64]>, seal: &mut HorizonCache) -> Result<(), PgError> {
        let gens = only.unwrap_or_default();
        let named = if gens.is_empty() { ptr::null() } else { gens.as_ptr() };
        // SAFETY: the partition is locked, and the entry and the list outlive the call.
        guard(|| unsafe {
            sift_f2_vac_settle_or_seal_parts(
                self.table.raw(),
                ptr::from_ref(entry).cast(),
                only.is_none(),
                named,
                gens.len() as c_int,
                only.is_some(),
                self.limits.horizon,
                seal.as_raw().cast(),
                ptr::null(),
                0,
            );
        })
    }
}

/// Writes column updates into their parts where a rewrite is due, and returns which parts to rewrite.
fn fold_column_updates(
    table: VacuumTable<'_>,
    entry: &SiftPartitionEntry,
    parts: &[SiftPartDesc],
    horizon: u64,
    fold_short: bool,
    rewrite: &[u64],
) -> Result<Vec<u64>, PgError> {
    let mut gens = rewrite.to_vec();
    gens.resize(parts.len().max(1), 0);
    // SAFETY: the list has room for every part.
    let count = guard(|| unsafe {
        cd_phase_visit(2);
        let listed = (parts.as_ptr().cast(), parts.len() as c_int);
        let (entry, out) = (ptr::from_ref(entry).cast(), gens.as_mut_ptr());
        sift_rs_col_delta_fold_gens(table.raw(), entry, listed, horizon, fold_short, out, rewrite.len() as c_int)
    })??;
    gens.truncate(count.max(0) as usize);
    Ok(gens)
}

impl F2VacSettleHost for Settle<'_, '_> {
    type Err = PgError;

    fn settle_delay(&mut self) -> Result<bool, PgError> {
        vacuum_delay()?;
        // SAFETY: reads the state of this backend.
        guard(|| unsafe { sift_r3_host_in_parallel_mode() })
    }

    fn settle_try_stage(&mut self, left: &mut u64, plan: &mut bool, deferred: &mut bool) -> Result<bool, PgError> {
        let mut stage = Stage::new(self.table, self.candidate, self.limits, self.dead)?;
        run_vac_stage(&mut stage, left, plan, deferred)
    }

    fn settle_lock(&mut self) -> Result<(), PgError> {
        let (table, part_id) = (self.table, self.candidate.part_id as u32);
        // SAFETY: the table is open.
        guard(|| unsafe { sift_part_lock_acquire(table.raw(), part_id, SIFT_PART_COMPACT, EXCLUSIVE_LOCK, false) })?;
        Ok(())
    }

    fn settle_unlock(&mut self) -> Result<(), PgError> {
        let (table, part_id) = (self.table, self.candidate.part_id as u32);
        // SAFETY: the table is open, and this backend holds the lock.
        guard(|| unsafe { sift_part_lock_release(table.raw(), part_id, SIFT_PART_COMPACT, EXCLUSIVE_LOCK) })
    }

    fn settle_cmp_planned(&mut self, left: &mut u64) -> Result<(), PgError> {
        compact_planned(self.table, self.candidate, &[], self.dead, self.limits.horizon, left)
    }

    fn settle_read_parts(&mut self) -> Result<Option<SettlePartsList>, PgError> {
        let Some(entry) = self.table.entry(self.candidate)? else { return Ok(None) };
        let rule: RewriteRule = self.table.rewrite_rule(self.limits.target, self.dead)?;
        let parts = self.table.parts(&entry)?;
        let list = parts.iter().map(|part| (part.part_gen, rule.applies(part))).collect();
        self.found = Some((entry, parts));
        Ok(Some((has_column_updates(&entry), list)))
    }

    fn settle_seal_and_compact(
        &mut self,
        settled: &[u64],
        rewrite: &[u64],
        column_updates: bool,
        left: &mut u64,
    ) -> Result<(), PgError> {
        let SettleLimits { horizon, raw, aggressive, .. } = self.limits;
        let found = self.found.take().ok_or_else(|| SiftError::invariant("VACUUM settles parts before it reads them"));
        let (entry, parts) = &found?;
        let mut seal = HorizonCache::new(raw)?;
        let before = *left;
        self.seal(entry, Some(settled), &mut seal)?;
        let folded;
        let rewrite = if column_updates {
            // SAFETY: reads the state of this backend.
            let fold_short = aggressive || !guard(|| unsafe { sift_r3_host_maint_is_autovacuum() })?;
            folded = fold_column_updates(self.table, entry, parts, horizon, fold_short, rewrite)?;
            &folded
        } else {
            rewrite
        };
        compact_chunks(self.table, entry, parts, rewrite, self.dead, horizon, left)?;
        compact_planned(self.table, entry, parts, self.dead, horizon, left)?;
        if *left < before {
            self.seal(entry, None, &mut seal)?;
        }
        if column_updates {
            self.table.drop_old_column_updates(entry, horizon)?;
        }
        Ok(())
    }

    fn settle_pace_pay(&mut self) -> Result<(), PgError> {
        pace_pay()
    }
}

/// How the parts of a group become one.
#[derive(Clone, Copy, Debug)]
struct PartMerge {
    join: bool,
    keep_level: bool,
    dead: DeadRowRule,
}

/// Rewrites a group of parts as one, and returns the bytes written.
fn compact_group(
    table: VacuumTable<'_>,
    entry: &SiftPartitionEntry,
    gens: &[u64],
    merge: PartMerge,
    horizon: u64,
) -> Result<u64, PgError> {
    let (cut, bridge) = (table.cut()?, table.needs_bridge()?);
    let mut result = CSiftCompactResult::default();
    // SAFETY: the partition is locked; the entry, the list and the result outlive the call.
    guard(|| unsafe {
        sift_f2_vac_compact_group(
            table.raw(),
            table.spec(),
            ptr::from_ref(entry).cast(),
            gens.as_ptr(),
            gens.len() as c_int,
            c_int::from(merge.join),
            merge.keep_level,
            merge.dead.keeps(),
            bridge,
            horizon,
            cut,
            ptr::null_mut(),
            &raw mut result,
            ptr::null_mut(),
        )
    })?;
    Ok(result.bytes_out)
}

fn can_rewrite(bytes: u64, parts: usize) -> Result<bool, PgError> {
    // SAFETY: compares the size with the write budget.
    guard(|| unsafe { sift_f2_vac_can_rewrite(bytes, parts as c_int) })
}

fn output_budget() -> Result<u64, PgError> {
    // SAFETY: reads a setting.
    guard(|| unsafe { sift_f2_vac_output_budget() })
}

/// Rewrites the parts named by `gens`, in groups that fit the budgets, until `left` is spent.
fn compact_chunks(
    table: VacuumTable<'_>,
    entry: &SiftPartitionEntry,
    parts: &[SiftPartDesc],
    gens: &[u64],
    dead: DeadRowRule,
    horizon: u64,
    left: &mut u64,
) -> Result<(), PgError> {
    if gens.is_empty() {
        return Ok(());
    }
    let inputs: Vec<_> = parts
        .iter()
        .map(|part| VacPartInput {
            part_gen: part.part_gen,
            nbytes: part.nbytes,
            part_mem: rewrite_memory(part),
            min_xid: part.min_xid,
            key_lo: part.key_lo,
            key_hi: part.key_hi,
        })
        .collect();
    for group in plan_compact_chunks(&inputs, gens, output_budget()?, maintenance_memory(2)) {
        if *left == 0 || step_spent() {
            break;
        }
        check_interrupts()?;
        if !can_rewrite(group.out_bytes, group.gens.len())? {
            break;
        }
        let merge = PartMerge { join: false, keep_level: false, dead };
        *left = left.saturating_sub(compact_group(table, entry, &group.gens, merge, horizon)?);
    }
    Ok(())
}

/// Merges parts of the partition as its levels ask, until `left` is spent. `before` are the parts that were there
/// when the VACUUM came to the partition, or none if all may be merged.
fn compact_planned(
    table: VacuumTable<'_>,
    candidate: &SiftPartitionEntry,
    before: &[SiftPartDesc],
    dead: DeadRowRule,
    horizon: u64,
    left: &mut u64,
) -> Result<(), PgError> {
    let Some(entry) = table.entry(candidate)? else { return Ok(()) };
    let (parts, cut) = (table.parts(&entry)?, table.cut()?);
    let budget = maintenance_memory(4).min(output_budget()?);
    let mut count = 0;
    let known = if before.is_empty() { ptr::null() } else { before.as_ptr() };
    // SAFETY: both lists and the cut outlive the call.
    let groups = guard(|| unsafe {
        sift_compact_plan_rewrites_cut(
            parts.as_ptr().cast(),
            parts.len() as c_int,
            known.cast(),
            before.len() as c_int,
            budget,
            &raw const cut,
            &raw mut count,
        )
    })?;
    // SAFETY: the plan has `count` groups, and stays until its memory context is reset.
    for group in unsafe { opt_slice(groups.cast_const(), count.max(0) as usize) } {
        // SAFETY: a group lists as many parts as it tells.
        let gens = unsafe { opt_slice(group.gens.cast_const(), group.n.max(0) as usize) };
        if *left == 0 || !can_rewrite(group.output_bytes, gens.len())? {
            break;
        }
        check_interrupts()?;
        let merge = PartMerge { join: group.join, keep_level: group.keep_level, dead };
        *left = left.saturating_sub(compact_group(table, &entry, gens, merge, horizon)?);
    }
    Ok(())
}

/// Why column updates had to stay beside their parts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdatesLeft {
    StillRead,
    InObjectStorage,
}

/// Writes every column update into its part. Returns why one had to stay, if any did.
pub fn fold_all_column_updates(rel: VacuumRel<'_>) -> Result<Option<UpdatesLeft>, PgError> {
    let (raw, table) = (rel.as_raw(), VacuumTable::open(rel)?);
    // SAFETY: the table is open and locked.
    let horizon = guard(|| unsafe {
        let oldest = vm_oldest_xid(raw)?;
        ddl_flush_all_slabs_try(raw)?;
        Ok::<_, SiftError>(xid_fxid_at(sift_f2d_read_next_fxid(), oldest as u32))
    })??;
    let (mut left, dead) = (u64::MAX, DeadRowRule::without_indexes(rel));
    let mut partitions = Partitions::read(rel)?;
    while let Some(entry) = partitions.next()? {
        check_interrupts()?;
        if !has_column_updates(&entry) {
            continue;
        }
        let parts = table.parts(&entry)?;
        let gens = fold_column_updates(table, &entry, &parts, horizon, true, &[])?;
        compact_chunks(table, &entry, &parts, &gens, dead, horizon, &mut left)?;
        table.drop_old_column_updates(&entry, horizon)?;
        let now = table.entry(&entry)?.ok_or_else(|| SiftError::invariant("a partition is gone while it is locked"))?;
        if table.tail(&now)?.has_col_delta {
            partitions.close()?;
            let remote = parts.iter().any(|part| part.ext_flags & SIFT_PART_EXT_REMOTE != 0);
            return Ok(Some(if remote { UpdatesLeft::InObjectStorage } else { UpdatesLeft::StillRead }));
        }
        pace_pay()?;
    }
    partitions.close()?;
    Ok(None)
}
