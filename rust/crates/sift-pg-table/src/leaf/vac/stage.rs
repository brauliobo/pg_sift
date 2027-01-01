//! Settles the parts of one partition without its lock: the new parts are written first, then published at once.

use super::dead::DeadRowRule;
use super::settle::SettleLimits;
use super::source::{EntryParts, HorizonCache};
use super::spool::{Item, Runs, Spool, SpoolPool, log_debug};
use super::{RewriteRule, VacuumTable, has_column_updates, maintenance_memory, rewrite_memory};
use crate::host::{
    find_key_ver_inner, sift_compact_batch_begin, sift_compact_batch_end, sift_compact_batch_publish,
    sift_dv_settle_due, sift_dv_settle_part, sift_f2_vac_can_rewrite, sift_f2_vac_output_budget,
    sift_f2_vac_stage_chunk, sift_f2s_lineage_has_consumers, sift_manifest_batch_expect, sift_manifest_batch_put,
    sift_manifest_batch_retire, sift_part_try_seal, sift_r3_dv_refresh_desc,
};
use crate::types::CSiftCompactBatch;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;
use sift_pg_base::pg::{PgError, check_interrupts, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::spool::sift_spool_write;
use sift_pg_sys::pg;
use sift_table_am::f2_vac_orch::{F2VacStageHost, StageEnd, StageStart, VacStageItemMeta, VacStagePartMeta};
use std::rc::Rc;

/// Changes to the parts of a partition that become visible together.
#[derive(Debug)]
struct RewriteBatch {
    raw: Box<CSiftCompactBatch>,
    entry: Rc<SiftPartitionEntry>,
    horizon: u64,
}

impl RewriteBatch {
    fn begin(
        table: VacuumTable<'_>,
        entry: Rc<SiftPartitionEntry>,
        version: u64,
        horizon: u64,
    ) -> Result<Self, PgError> {
        let mut raw = Box::new(CSiftCompactBatch::new_zeroed());
        raw.rel = table.rel.as_raw();
        raw.entry = Rc::as_ptr(&entry).cast();
        raw.spec = table.spec();
        raw.cut = table.cut()?;
        raw.horizon = horizon;
        // SAFETY: the batch keeps its address and its entry until it ends.
        guard(|| unsafe { sift_compact_batch_begin(&raw mut *raw, version) })?;
        Ok(Self { raw, entry, horizon })
    }

    /// Takes over a part that is not rewritten, with settled delete marks and sealed where possible.
    fn keep(&mut self, stored: &SiftPartDesc, seal: &mut HorizonCache) -> Result<(), PgError> {
        let part_id = self.entry.part_id as u32;
        let (raw, horizon) = (&mut *self.raw, self.horizon);
        // SAFETY: the batch is open, and both descriptions of the part outlive the calls.
        guard(|| unsafe {
            let mut current = *stored;
            let part = &raw mut current;
            if (*part).dv_blk != INVALID_BLOCK_NUMBER {
                let mut length = 0;
                sift_r3_dv_refresh_desc(sift_pg_base::pg::held(raw.rel), part.cast(), &raw mut length)?;
                if sift_dv_settle_due(part.cast(), horizon) {
                    sift_manifest_batch_expect(raw.list.cast(), stored, length);
                    let (mut old, mut count) = (ptr::null_mut(), 0);
                    sift_dv_settle_part(&*raw.rel, part_id, part.cast(), horizon, &raw mut old, &raw mut count);
                    let output = SiftPartDesc { header_blk: INVALID_BLOCK_NUMBER, ..*part };
                    sift_spool_write(raw.outputs.cast(), (&raw const output).cast(), size_of::<SiftPartDesc>());
                    sift_manifest_batch_retire(raw.list.cast(), old, count);
                    raw.changed = true;
                } else {
                    *part = *stored;
                }
            }
            raw.changed |= sift_part_try_seal(
                &*raw.rel,
                part_id,
                &mut *part.cast(),
                &mut *core::ptr::from_mut(seal.cache()).cast(),
            );
            raw.plan_rewrites |= (*part).level > 0 || u32::from((*part).flags) & SIFT_PART_FLAG_UNFROZEN != 0;
            sift_manifest_batch_put(raw.list.cast(), part);
            Ok::<_, SiftError>(())
        })??;
        Ok(())
    }

    fn put(&mut self, part: &SiftPartDesc) -> Result<(), PgError> {
        // SAFETY: the batch is open.
        guard(|| unsafe { sift_manifest_batch_put(self.raw.list.cast(), part) })
    }

    /// Writes the next `count` parts of the group as new ones and returns the bytes written.
    fn rewrite(&mut self, group: &mut Spool<SiftPartDesc>, count: i32) -> Result<u64, PgError> {
        // SAFETY: the batch is open, and the group holds that many parts.
        Ok(guard(|| unsafe { sift_f2_vac_stage_chunk(&raw mut *self.raw, group.reader().as_ptr().cast(), count) })??)
    }

    fn publish(&mut self) -> Result<bool, PgError> {
        // SAFETY: the batch is open.
        Ok(guard(|| unsafe { sift_compact_batch_publish(&raw mut *self.raw) })??)
    }

    /// Frees what the batch holds. A cancel must not stop this halfway.
    fn end(&mut self) -> Result<(), PgError> {
        // SAFETY: the batch is open, and nothing uses it any more.
        guard(|| unsafe {
            pg::InterruptHoldoffCount += 1;
            sift_compact_batch_end(&raw mut *self.raw);
            pg::InterruptHoldoffCount -= 1;
        })
    }
}

/// What the parts of the partition are sorted into before the first is rewritten.
#[derive(Debug)]
struct Sorting<'a> {
    parts: EntryParts<'a>,
    entry: Rc<SiftPartitionEntry>,
    version: u64,
    keep: Spool<SiftPartDesc>,
    rewrite: Runs,
    page: Vec<SiftPartDesc>,
    widest: usize,
}

impl Sorting<'_> {
    fn close(self) -> Result<(), PgError> {
        self.parts.close()?;
        self.keep.close()?;
        self.rewrite.close()
    }
}

/// The rewrites, group by group.
#[derive(Debug)]
struct Rewriting {
    batch: RewriteBatch,
    order: Spool<Item>,
    group: Spool<SiftPartDesc>,
    next: Option<SiftPartDesc>,
}

#[derive(Debug)]
pub struct Stage<'a, 's> {
    table: VacuumTable<'a>,
    candidate: &'s SiftPartitionEntry,
    limits: SettleLimits,
    rule: RewriteRule,
    pool: SpoolPool,
    sorting: Option<Sorting<'a>>,
    kept: Option<Spool<SiftPartDesc>>,
    rewriting: Option<Rewriting>,
}

fn out_of_order() -> PgError {
    SiftError::invariant("VACUUM takes a step before the one it needs").into()
}

impl<'a, 's> Stage<'a, 's> {
    pub fn new(
        table: VacuumTable<'a>,
        candidate: &'s SiftPartitionEntry,
        limits: SettleLimits,
        dead: DeadRowRule,
    ) -> Result<Self, PgError> {
        let rule = table.rewrite_rule(limits.target, dead)?;
        let pool = SpoolPool::new(maintenance_memory(1) as usize);
        Ok(Self { table, candidate, limits, rule, pool, sorting: None, kept: None, rewriting: None })
    }

    fn sorting(&mut self) -> Result<&mut Sorting<'a>, PgError> {
        self.sorting.as_mut().ok_or_else(out_of_order)
    }

    fn rewriting(&mut self) -> Result<&mut Rewriting, PgError> {
        self.rewriting.as_mut().ok_or_else(out_of_order)
    }
}

impl F2VacStageHost for Stage<'_, '_> {
    type Err = PgError;

    fn stage_preflight(&mut self) -> Result<StageStart, PgError> {
        let (table, candidate) = (self.table, self.candidate);
        let (version, entry) = guard(|| find_key_ver_inner(table.rel.handle(), Some(&candidate.key_lo), false))??;
        if entry.part_id != candidate.part_id || entry.key_lo != candidate.key_lo || entry.nparts == 0 {
            return Ok(StageStart::NothingToDo);
        }
        // SAFETY: the table is open.
        if has_column_updates(&entry)
            || guard(|| unsafe { sift_f2s_lineage_has_consumers(table.rel.handle()) })?
            || (entry.total_dead > 0 && table.needs_bridge()?)
        {
            return Ok(StageStart::NotPossible);
        }
        self.sorting = Some(Sorting {
            parts: EntryParts::open(table, entry)?,
            entry: Rc::new(entry),
            version,
            keep: self.pool.spool()?,
            rewrite: Runs::new(self.pool.clone()),
            page: Vec::new(),
            widest: 0,
        });
        Ok(StageStart::Go)
    }

    fn stage_classify_next(&mut self, metas: &mut Vec<VacStagePartMeta>) -> Result<bool, PgError> {
        let rule = self.rule;
        let sorting = self.sorting()?;
        metas.clear();
        sorting.page.clear();
        let Some(parts) = sorting.parts.next()? else { return Ok(false) };
        sorting.page.extend_from_slice(parts);
        sorting.widest = sorting.widest.max(parts.len());
        metas.extend(parts.iter().map(|part| VacStagePartMeta {
            level: part.level,
            flags: u32::from(part.flags),
            has_dv: part.dv_blk != INVALID_BLOCK_NUMBER,
            needs_compact: rule.applies(part),
        }));
        Ok(true)
    }

    fn stage_classify_apply(&mut self, keep: &[bool]) -> Result<(), PgError> {
        let sorting = self.sorting()?;
        let mut rewrite = Vec::new();
        for (part, &keep) in sorting.page.iter().zip(keep) {
            if keep {
                sorting.keep.push(part)?;
            } else {
                rewrite.push(*part);
            }
        }
        sorting.rewrite.add(&mut rewrite)
    }

    fn stage_classify_drop(&mut self) -> Result<(), PgError> {
        self.sorting.take().ok_or_else(out_of_order)?.close()
    }

    fn stage_classify_finish(&mut self) -> Result<u32, PgError> {
        let sorting = self.sorting()?;
        let (cursor, runs) = (sorting.parts.cursor(), sorting.rewrite.count());
        log_debug(&format!(
            "sift vacuum classification: parts={} window={} pages={} replay={} runs={runs}",
            cursor.ordinal,
            sorting.widest,
            cursor.chain.steps,
            cursor.reads.saturating_sub(cursor.chain.steps),
        ))?;
        if runs == 0 {
            self.stage_classify_drop()?;
        }
        Ok(runs)
    }

    fn stage_batch_begin(&mut self) -> Result<(u64, u64), PgError> {
        let Sorting { entry, version, keep, rewrite, .. } = self.sorting.take().ok_or_else(out_of_order)?;
        // SAFETY: reads a setting.
        let budget = guard(|| unsafe { sift_f2_vac_output_budget() })?;
        let (order, group) = (rewrite.finish()?, self.pool.spool()?);
        let batch = RewriteBatch::begin(self.table, entry, version, self.limits.horizon)?;
        self.kept = Some(keep);
        self.rewriting = Some(Rewriting { batch, order, group, next: None });
        Ok((budget, maintenance_memory(2)))
    }

    fn stage_keep_parts(&mut self) -> Result<(), PgError> {
        let mut seal = HorizonCache::new(self.limits.raw)?;
        let mut kept = self.kept.take().ok_or_else(out_of_order)?;
        let batch = &mut self.rewriting()?.batch;
        kept.rewind()?;
        while let Some(part) = kept.read()? {
            check_interrupts()?;
            batch.keep(&part, &mut seal)?;
        }
        kept.close()
    }

    fn stage_ord_next(&mut self) -> Result<Option<VacStageItemMeta>, PgError> {
        let rewriting = self.rewriting()?;
        check_interrupts()?;
        let item = rewriting.order.read()?;
        rewriting.next = item.map(|item| item.part);
        Ok(item.map(|item| VacStageItemMeta {
            same_gen: item.leads(),
            nbytes: item.part.nbytes,
            part_mem: rewrite_memory(&item.part),
        }))
    }

    fn stage_grp_write(&mut self) -> Result<(), PgError> {
        let rewriting = self.rewriting()?;
        let part = rewriting.next.take().ok_or_else(out_of_order)?;
        rewriting.group.push(&part)
    }

    fn stage_flush_window(&mut self, bytes: u64, count: i32, left: &mut u64, last: bool) -> Result<(), PgError> {
        let empty = if last { None } else { Some(self.pool.spool()?) };
        let Rewriting { batch, group, .. } = self.rewriting()?;
        group.rewind()?;
        // SAFETY: compares the size with the write budget.
        if *left > 0 && guard(|| unsafe { sift_f2_vac_can_rewrite(bytes, count) })? {
            *left = left.saturating_sub(batch.rewrite(group, count)?);
        } else {
            while let Some(part) = group.read()? {
                batch.put(&part)?;
            }
        }
        match empty {
            Some(empty) => core::mem::replace(group, empty).close(),
            None => Ok(()),
        }
    }

    fn stage_batch_publish(&mut self, left: &mut u64, rest: u64, plan: &mut bool) -> Result<(), PgError> {
        log_debug(&format!("sift vacuum rewrites: allowance={left} written={}", left.saturating_sub(rest)))?;
        let batch = &mut self.rewriting()?.batch;
        if batch.publish()? {
            *left = rest;
            *plan = batch.raw.plan_rewrites;
        }
        Ok(())
    }

    fn stage_batch_end(&mut self) -> Result<(), PgError> {
        self.rewriting()?.batch.end()
    }

    fn stage_result(&mut self) -> Result<StageEnd, PgError> {
        let Rewriting { batch, order, group, .. } = self.rewriting.take().ok_or_else(out_of_order)?;
        order.close()?;
        group.close()?;
        Ok(if batch.raw.committed {
            StageEnd::Published
        } else if batch.raw.changed && self.table.entry(self.candidate)?.is_some_and(|now| has_column_updates(&now)) {
            StageEnd::Refused
        } else {
            StageEnd::Deferred
        })
    }
}
