/*
 * col/f2/vacuum/run.c - the maintenance that VACUUM, autovacuum and sift.col_maintain() ask of a sift_col index.
 *
 * What a vacuum needs of the index before it can finish is metadata work: the stage is written, the matured extents are given back, the slabs that are due become parts, the parts
 * every inserter of which is settled are sealed. The rewriting of parts (compaction, a merge, the scope summaries, the tail of the file) is handed to the maintenance workers as
 * requests of SiftMaintShmem when an autovacuum worker runs it and there is one, so that a vacuum of the heap does not wait for it; a VACUUM someone runs, a server without the queue
 * and sift.col_maintain() do all of it here before they return, an autovacuum's within sift.vacuum_rewrite_limit.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/shm/lease.h"

#include "access/parallel.h"
#include "access/relation.h"
#include "access/transam.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/journal.h"
#include "col/f2/compact/compact.h"
#include "col/f2/compact/batch.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/del/slab.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_plan.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/parallel.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/derived/derived.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/pg.h"
#include "core/catname.h"
#include "core/errctx.h"
#include "core/f2/progress.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/restrict.h"
#include "core/sift.h"
#include "core/u64set.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"

/* The slabs that are due (f2_del_slab.h) become parts, the deletion vectors are consolidated; a young slab of references stays for the next row that rewrites one of its rows */
static void
settle_due(Relation rel, const SiftPartSpec *spec, FullTransactionId horizon, bool backpressure)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	const uint64 budget = sift_f2_step_budget();

	for (int i = 0; i < mr.n && !sift_maint_step_spent(budget); i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];

		SiftSlabDue slab = sift_l0_slab_due(rel, e, horizon);

		sift_vacuum_delay_point();
		if (!backpressure && slab.state == SIFT_SLAB_DUE)
			(void) sift_l0_slab_flush_at(rel, e->part_id, e->key_lo, spec, slab.head);
		if (!sift_maint_step_spent(budget) && sift_part_pd_head(rel, e) != InvalidBlockNumber && (!AmAutoVacuumWorkerProcess() || sift_pend_del_foldable(rel, e->part_id, e->key_lo, 0, false, NULL)))
			(void) sift_del_bulk(rel, e->part_id, e->key_lo, NULL, 0, true, spec);
		if (!sift_maint_step_spent(budget))
			(void) sift_dv_consolidate(rel, e->part_id, e->key_lo);
		sift_f2_pace_pay();
	}
	pfree(mr.entries);
}

/* Data bytes that fit once each page pays its WAL image, with one page kept for incidental WAL. */
static uint64
rewrite_output_budget(uint64 spent)
{
	const uint64 budget = sift_f2_step_budget();
	const uint64 avail = budget - Min(budget, spent);
	const uint64 page = sift_maint_page_write_cost(NULL, 1);
	const uint64 fit = avail / page;

	return (fit > 0 ? fit - 1 : 0) * BLCKSZ;
}

uint64
sift_f2_vac_output_budget(void)
{
	return sift_maint_step_active() ? rewrite_output_budget(0) : UINT64_MAX;
}

bool
sift_f2_vac_can_rewrite(uint64 output, int nparts)
{
	const uint64 pages = (output + BLCKSZ - 1) / BLCKSZ + 1;

	return sift_maint_step_can_write_est(sift_f2_step_budget(), sift_maint_page_write_cost(NULL, pages), nparts == 1);
}

/* Small chains can be settled as patches. A base rewrite has the same size test as absorbing an overlapping L2 run, with a ceiling on retained patch pages. */
bool
sift_f2_fold_due(Relation rel, SiftColDeltaAnchor anchor, uint64 bytes)
{
	uint32		npages = anchor.npages;
	uint32		max_pages = (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES);
	uint32		ceiling = Min(SIFT_CDDIR_SOFT_FOLD_PAGES, max_pages);

	if (rel->rd_rel->relkind != RELKIND_INDEX)
		return sift_col_delta_fold_due(npages, bytes);
	ceiling = Min(ceiling, (uint32) (2 * SIFT_COL_DELTA_FOLD_MAX_PAGES));
	return npages >= ceiling || (!(anchor.flags & SIFT_CDLA_TID_ONLY) && npages >= SIFT_COL_DELTA_FOLD_MIN_PAGES &&
		(uint64) npages * BLCKSZ * SIFT_COMPACT_L2_SHARE >= bytes);
}

static void
release_chunk(void)
{
	sift_colz_cctx_release();
	sift_mem_trim_os();
}

uint64
sift_f2_vac_stage_chunk(SiftCompactBatch *batch, SiftSpool *source, int n)
{
	uint64 written = sift_compact_batch_stage(batch, source, n);

	release_chunk();
	return written;
}

bool
sift_f2_vac_compact_group(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e,
						  const uint64 *gens, int ngens, SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped, FullTransactionId horizon, SiftCompactCut cut,
						  MemoryContext cx, SiftCompactResult *res, bool *progress)
{
	MemoryContext tmp = NULL,
				old = NULL;

	if (cx != NULL)
		old = MemoryContextSwitchTo(cx);
	else
	{
		tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift vacuum compaction");
		old = MemoryContextSwitchTo(tmp);
	}
	if (!sift_partition_compact_opts(rel, e->part_id, e->key_lo, gens, ngens, spec, cut, horizon,
								  action, keep_level, keep_dead, scoped, res))
	{
		MemoryContextSwitchTo(old);
		if (tmp != NULL)
			MemoryContextDelete(tmp);
		else
			MemoryContextReset(cx);
		return false;
	}
	if (progress != NULL)
		*progress |= res->promoted || res->dead_dropped > 0 || res->aborted_dropped > 0 || (res->nparts_out > 0 && res->nparts_out < ngens);
	MemoryContextSwitchTo(old);
	if (tmp != NULL)
	{
		MemoryContextDelete(tmp);
		release_chunk();
	}
	return true;
}

SiftMaintStep
sift_f2_vac_fold_high_cd(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
						SiftCompactCut cut, MemoryContext cx, uint64 *written, bool keep_dead, bool *progress)
{
	const uint64 budget = sift_limit(col_delta_fold_budget, SIFT_COL_DELTA_HIGH_FOLD_BUDGET);
	int			np;
	SiftPartDesc *parts;
	uint64	   *gens;
	int			n;
	SiftMaintStep result = SIFT_MSTEP_DONE;
	SiftPartitionEntry fresh;

	*progress = false;
	if (*written >= budget)
		return SIFT_MSTEP_MORE;
	parts = sift_manifest_read_parts(rel, e, &np);
	gens = palloc(Max(np, 1) * sizeof(*gens));
	n = sift_col_delta_fold_gens(rel, e, parts, np, horizon, false, gens, 0);
	const bool	scoped = n > 0 && sift_f2s_bridge_needed(rel);
	for (int i = 0; i < n; i++)
	{
		SiftCompactResult res = {0};

		if (*written >= budget ||
			(sift_worker_paced() && *written > 0 && sift_pacer_should_yield(SIFT_TIER_P1, InvalidOid, GetCurrentTimestamp())))
		{
			result = SIFT_MSTEP_MORE;
			break;
		}
		sift_vacuum_delay_point();
		if (sift_f2_vac_compact_group(rel, spec, e, &gens[i], 1, SIFT_COMPACT_TRY_JOIN, true, keep_dead, scoped, horizon, cut, cx, &res, progress))
		{
			*written += res.bytes_out;
			sift_f2_trace_step(1, res.bytes_out);
			MemoryContextReset(cx);
		}
		else if (result == SIFT_MSTEP_DONE)
			result = SIFT_MSTEP_DEFERRED;
		sift_f2_pace_pay();
	}
	if (n == 0)
	{
		SiftColDeltaGc gc = sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);

		*written += gc.bytes_written;
		*progress |= gc.gone;
		if (gc.bytes_written > 0)
			sift_f2_trace_step(1, gc.bytes_written);
	}
	pfree(gens);
	pfree(parts);
	if (result == SIFT_MSTEP_DONE && sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh) && sift_f2_vac_has_high_cd(rel, &fresh))
		return SIFT_MSTEP_DEFERRED;
	return result;
}

/*
 * The groups of one partition, compacted in plan order while the bytes written stay under budget and, in a worker, the pacer does not ask it to yield (once it wrote: a higher tier waiting
 * for a worker would otherwise send every turn back with nothing done); a compact_l1 step drains full L1 buckets before promoting more L0 parts.
 * MORE: groups remain after progress, or the budget or pacer stopped a step that wrote. DEFERRED: earlier work exhausted the budget before compaction wrote, a group found an unsettled deletion, or another compaction holds the partition (BUSY, the shorter wait, when it has SIFT_COMPACT_L0_FANOUT level-0 parts).
 */
SiftMaintStep
sift_f2_vac_compact_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget, uint64 *written,
							  const SiftMaintClaim *paced, bool all, bool l0_only, bool keep_dead, uint8 compact, bool *progress)
{
	int			np,
				ngroups;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		settle_deltas = false;
	const SiftCompactMode mode = paced != NULL ? (paced->kind == SIFT_MK_COMPACT_L2 ? SIFT_COMPACT_BACKGROUND : SIFT_COMPACT_LIGHT) :
		AmAutoVacuumWorkerProcess() ? SIFT_COMPACT_AUTOVACUUM : SIFT_COMPACT_FOREGROUND;
	const uint64 spent = sift_maint_step_active() ? sift_maint_step_bytes() : 0;
	const uint64 full_budget = sift_f2_vac_plan_budget(budget);
	const uint64 plan_budget = spent > 0 ? Min(full_budget, rewrite_output_budget(spent)) : full_budget;
	SiftCompactGroup *groups = all ? sift_compact_plan_all_cut(parts, np, sift_maint_worker_budget_bytes(4, 1), &cut, &ngroups) :
		sift_f2_vac_plan_partition(rel, spec, e, parts, np, horizon, cut, keep_dead, mode, compact, plan_budget, &ngroups, &settle_deltas, paced && paced->part_id != 0);
	SiftMaintStep r = SIFT_MSTEP_DONE;
	const bool	scoped = ngroups > 0 && sift_f2s_bridge_needed(rel);
	const SiftCompactAction rewrite = !keep_dead && (all || (compact & SIFT_COMPACT_REWRITE_DEAD) != 0)
		? SIFT_COMPACT_DROP_DEAD : SIFT_COMPACT_TRY_JOIN;
	if (!all && ngroups == 0 && plan_budget < full_budget &&
		sift_f2_vac_planned_groups(rel, spec, e, horizon, cut, keep_dead, mode, compact, NULL, NULL) > 0)
		return SIFT_MSTEP_MORE;
	if (ngroups == 0 && settle_deltas && !l0_only && !sift_maint_step_spent(sift_f2_step_budget()))
		(void) sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);
	bool		saw_unsettled = false,
				saw_lock_busy = false;
	for (int k = 0; k < ngroups; k++)
	{
		SiftCompactResult res = {0};
		SiftCompactAction action = groups[k].join ? SIFT_COMPACT_JOIN_ONLY : rewrite;
		if (l0_only ? !sift_compact_drains_l0(parts, np, &groups[k], e->l0_count, keep_dead, sift_f2_compact_policy(rel).dead_scale) : !sift_f2_vac_mode_runs_group(mode, parts, np, &groups[k]))
		{
			if (l0_only && paced != NULL && r == SIFT_MSTEP_DONE)
			{
				sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
				r = SIFT_MSTEP_DEFERRED;
			}
			continue;
		}
		if (!all && e->l0_count < (int) sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX) &&
			sift_fsm_quarantine_backpressure_for(rel, (groups[k].output_bytes + BLCKSZ - 1) / BLCKSZ))
		{
			if (paced != NULL && r == SIFT_MSTEP_DONE)
				sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
			if (r == SIFT_MSTEP_DONE)
				r = SIFT_MSTEP_DEFERRED;
			continue;
		}
		if (*written >= budget || (paced != NULL && *written > 0 && sift_pacer_should_yield(paced->tier, InvalidOid, GetCurrentTimestamp())))
			return SIFT_MSTEP_MORE;
		if (!sift_f2_vac_can_rewrite(groups[k].output_bytes, groups[k].n))
			return paced == NULL || *written > 0 || *progress || (spent > 0 && groups[k].output_bytes <= sift_f2_vac_output_budget())
				? SIFT_MSTEP_MORE : (r == SIFT_MSTEP_DONE ? SIFT_MSTEP_DEFERRED : r);
		sift_vacuum_delay_point();
		sift_maint_stage(SIFT_PHASE_WRITE, k, ngroups);
		bool ok = sift_f2_vac_compact_group(rel, spec, e, groups[k].gens, groups[k].n, action, groups[k].keep_level, keep_dead, scoped, horizon, cut, cx, &res, progress);
		/* When L0 fanout is due under a pinned snapshot and dead-row rewrite hit unsettled deletes, fall back to lossless merge so L0 stays bounded. */
		if (!ok && res.fail_reason == SIFT_COMPACT_FAIL_UNSETTLED_DV && action == SIFT_COMPACT_DROP_DEAD && !groups[k].join &&
			groups[k].n >= SIFT_COMPACT_L0_FANOUT && sift_compact_group_l0(parts, np, &groups[k], false, 0))
			ok = sift_f2_vac_compact_group(rel, spec, e, groups[k].gens, groups[k].n, SIFT_COMPACT_TRY_JOIN, groups[k].keep_level, keep_dead, scoped, horizon, cut, cx, &res, progress);
		if (!ok)
		{
			if (res.fail_reason == SIFT_COMPACT_FAIL_UNSETTLED_DV)
				saw_unsettled = true;
			else
				saw_lock_busy = true;
		}
		*written += res.bytes_out;
		sift_f2_trace_step(1, res.bytes_out);
		MemoryContextReset(cx);
		release_chunk();
		sift_f2_pace_pay();
	}
	if (*progress)
	{
		if (paced != NULL)
			sift_maint_skip(SIFT_SKIP_NONE);
		r = SIFT_MSTEP_DONE;
	}
	else if (saw_lock_busy)
	{
		if (paced != NULL)
			sift_maint_skip(SIFT_SKIP_LOCK_BUSY);
		r = SIFT_MSTEP_BUSY;
	}
	else if (saw_unsettled)
	{
		if (paced != NULL)
			sift_maint_skip_until(SIFT_SKIP_UNSETTLED_DV, horizon.value);
		r = e->l0_count >= SIFT_COMPACT_L0_FANOUT ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DEFERRED;
	}
	if (r == SIFT_MSTEP_DONE && paced != NULL)
	{
		SiftPartitionEntry fresh;

		if (sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh))
		{
			if ((*progress || (compact != 0 && *written > 0)) && sift_f2_vac_planned_groups(rel, spec, &fresh, horizon, cut, keep_dead, mode, compact, NULL, NULL) > 0)
				r = SIFT_MSTEP_MORE;
			else if (mode == SIFT_COMPACT_LIGHT && !l0_only &&
					 sift_f2_vac_planned_groups(rel, spec, &fresh, horizon, cut, keep_dead, SIFT_COMPACT_BACKGROUND, compact, NULL, NULL) > 0)
				(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_L2, fresh.part_id, fresh.key_lo);
		}
	}
	return r;
}

static bool
delta_work_remains(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *partition)
{
	SiftPartitionEntry entry;
	SiftColDeltaAnchor anchor;

	if (!sift_manifest_find_entry(rel, partition->part_id, partition->key_lo, &entry))
		return false;
	anchor = sift_manifest_read_col_delta(rel, &entry);
	if (anchor.delta_head_blkno == InvalidBlockNumber)
		return false;
	return rel->rd_rel->relkind != RELKIND_INDEX || spec->preagg_decl != NULL || spec->kll != NULL ||
		sift_f2_fold_due(rel, anchor, entry.total_bytes);
}

SiftMaintStep
sift_compact_foreground(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *initial, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget,
				   uint64 *written, bool all, bool l0_only, uint64 *cd_written)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, compact_foreground_visits, count));
	MemoryContext plan_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction plan");
	SiftPartitionEntry e;
	SiftMaintStep step = SIFT_MSTEP_DONE;
	bool		progress = false;

	sift_part_lock_acquire(rel, initial->part_id, SIFT_PART_COMPACT, ExclusiveLock, false);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (cd_written != NULL && sift_manifest_find_entry(rel, initial->part_id, initial->key_lo, &e) &&
			sift_f2_fold_pages(rel, &e) >= SIFT_COL_DELTA_FOLD_MAX_PAGES)
			step = sift_f2_vac_fold_high_cd(rel, spec, &e, horizon, cut, cx, cd_written, false, &progress);
		while (step == SIFT_MSTEP_DONE)
		{
			MemoryContext old = MemoryContextSwitchTo(plan_cx);

			progress = false;
			if (sift_manifest_find_entry(rel, initial->part_id, initial->key_lo, &e))
				step = sift_f2_vac_compact_partition(rel, spec, &e, horizon, cut, cx, budget, written, NULL, all, l0_only, false, 0, &progress);
			MemoryContextSwitchTo(old);
			MemoryContextReset(plan_cx);
			if (!progress)
				break;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
		sift_part_lock_release(rel, initial->part_id, SIFT_PART_COMPACT, ExclusiveLock);
	}
	PG_END_TRY();
	MemoryContextDelete(plan_cx);
	return step;
}

/* The blocks a compaction freed wait in the quarantine for the readers of the manifest it replaced: the first cut frees them, so that the holders at the end of the file have room to move into */
SiftTailShrinkResult
sift_f2_vac_shrink_tail(Relation rel, FullTransactionId horizon, int64 hot_cut, SiftMaintCursor *cursor)
{
	bool		reloc_busy = false;
	SiftTailShrinkResult shrink,
				end;

	sift_maint_stage(SIFT_PHASE_TRUNCATE, 0, 2);
	shrink = sift_fsm_tail_shrink(rel, false);
	if (shrink.standby_skipped)
		return shrink;
	sift_maint_stage(SIFT_PHASE_RELOCATE, 0, 0);
	cursor->active = sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), horizon, hot_cut, false, false, 0, &reloc_busy);
	sift_maint_stage(SIFT_PHASE_TRUNCATE, 1, 2);
	end = sift_fsm_tail_shrink(rel, false);
	if (end.standby_skipped)
		return end;
	if (reloc_busy)
		end.lock_skipped = true;
	return end;
}

/* Requests what the rewriting of the index needs; false when the queue is not there (nothing is left half asked: the caller does it) */
static bool
hand_off(Relation rel, const SiftPartSpec *spec, const SiftManifestRead *mr, FullTransactionId horizon, SiftCompactCut cut, bool backpressure)
{
	if (!AmAutoVacuumWorkerProcess() || !sift_maint_here_available())
		return false;
	for (int i = 0; i < mr->n; i++)
	{
		const SiftPartitionEntry *e = &mr->entries[i];
		bool		settle_deltas;
		int			ngroups = sift_f2_vac_planned_groups(rel, spec, e, horizon, cut, false, SIFT_COMPACT_AUTOVACUUM, 0, &settle_deltas, NULL);

		if (sift_l0_slab_due(rel, e, horizon).state != SIFT_SLAB_ABSENT && !sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id, e->key_lo))
			return false;
		if (sift_f2_vac_has_high_cd(rel, e) || (ngroups > 0 && e->l0_count >= SIFT_COMPACT_L0_FANOUT) ||
			((ngroups > 0 || settle_deltas) &&
			 sift_f2_vac_planned_groups(rel, spec, e, horizon, cut, false, SIFT_COMPACT_BACKGROUND, 0, NULL, NULL) > 0))
		{
			if (!sift_f2_vac_request_compact(rel, e, true))
				return false;
		}
		else if (ngroups > 0)
			return false;
		else if (settle_deltas && !backpressure && !sift_maint_step_spent(sift_f2_step_budget()))
			(void) sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);
	}
	return sift_f2_maint_queue_rewrites(rel, mr, backpressure);
}

static bool
lookup_compact_owed(Relation rel)
{
	return sift_f2_rel(rel)->spec.preagg && sift_list_lookup_option(rel) != NULL && sift_vacuum_snapshot_blocked();
}

typedef struct OwedCompact
{
	int			n;
	SiftPartitionEntry entries[];
} OwedCompact;

static void
owed_lookup_compact(Relation rel, const void *arg, int message_level pg_attribute_unused())
{
	const OwedCompact *c = arg;
	SiftF2Rel *f = sift_f2_rel(rel);
	FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
	SiftCompactCut cut = sift_f2_rel_cut(f);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift owed compaction");
	uint64		written = 0, folded = 0;

	bool		compact = true;

	for (int i = 0; i < c->n && compact; i++)
	{
		SiftMaintStep step = sift_compact_foreground(rel, &f->spec, &c->entries[i], horizon, cut, cx,
												sift_vacuum_rewrite_budget(false), &written, false, false, &folded);

		compact = step != SIFT_MSTEP_MORE;
	}
	MemoryContextDelete(cx);
}

/* The tail of the file a VACUUM in parallel mode owed to the end of its transaction: the scope refresh, relocation and cuts it could not run (core/maint/vacuum.h) */
static void
owed_tail(Relation rel, const void *arg pg_attribute_unused(), int message_level pg_attribute_unused())
{
	bool		skip_scope = false;
	bool		scoped = sift_f2_scoped(rel);
	bool		backpressure = sift_fsm_quarantine_backpressure(rel);

	if (scoped && !backpressure)
		skip_scope = sift_f2_scope_refresh(rel) > 0;
	else
	{
		if (scoped)
			(void) sift_f2_scope_request_refresh(rel);
		sift_f2s_bridge_prune(rel);
	}
	(void) sift_fsm_tail_shrink(rel, false);
	(void) sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), sift_standby_safe_horizon(rel, false), sift_f2_hot_cut(sift_f2_rel(rel)), skip_scope, false, 0, NULL);
	(void) sift_fsm_tail_shrink(rel, false);
}

static uint64
fsm_reusable_from_stats(const SiftFsmStats *fs)
{
	uint64		reusable = 0;

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		reusable += fs->class_blocks[k];
	return reusable;
}

/*
 * O(1) clean-index fast path: when a previous foreground pass verified that at the current manifest version every part is already sealed with no DVs, no partition has a PartTail /
 * L0 slab / pending-delete chain, and no FSM quarantine, orphan sweep, tail truncation, tier/TTL policy, or hot-cut movement is due, skip the four full-manifest / all-parts passes.
 */
static bool
clean_maint_fast_path(Relation rel, SiftF2VacuumMode mode, bool changed, SiftCompactCut cut, SiftColMetaPageData *meta_out)
{
	SiftMaintCleanStamp clean;
	SiftColMetaPageData meta;
	SiftTierPolicy tier;
	SiftTtlPolicy ttl;
	SiftFsmStats fs;

	if (mode == SIFT_F2_VACUUM_MERGE_ALL || changed || !rel->rd_index->indisvalid)
		return false;
	if (!sift_maint_clean_get(rel->rd_locator.dbOid, rel->rd_locator.spcOid, rel->rd_locator.relNumber, &clean))
		return false;
	meta = sift_col_meta_read(rel);
	if (meta.manifest_version != clean.manifest_version ||
		meta.next_gen != clean.next_gen ||
		meta.scope_dir_gen != clean.scope_dir_gen ||
		meta.tier_dir_gen != clean.tier_dir_gen ||
		meta.state_flags != clean.state_flags ||
		meta.npartitions != clean.npartitions ||
		meta.high_water != clean.high_water ||
		meta.total_dead != 0 ||
		meta.jrnl_blk != InvalidBlockNumber ||
		meta.failures_consec != 0 ||
		(clean.has_hot_parts && cut.at != clean.hot_cut))
		return false;
	if (RelationGetNumberOfBlocks(rel) > meta.high_water ||
		sift_fsm_sweep_due(rel) ||
		sift_tier_policy_of(rel, &tier) ||
		sift_ttl_policy_of(rel, &ttl))
		return false;
	fs = sift_fsm_stats_fast(rel);
	if (fs.quarantine_blocks != 0 || fs.struct_pending_blocks != 0 ||
		fs.meta_free != clean.meta_free ||
		fsm_reusable_from_stats(&fs) != clean.reusable_blocks)
		return false;
	if (sift_col_track_on(rel))
	{
		SiftColMetaPageData after_track;

		(void) sift_f2_track_seal_step(rel, false, !AmAutoVacuumWorkerProcess(), 0);
		after_track = sift_col_meta_read(rel);
		if (memcmp(&after_track, &meta, sizeof(meta)) != 0)
			return false;
	}
	*meta_out = meta;
	return true;
}

static void
clean_maint_record(Relation rel, const SiftColMetaPageData *meta, const SiftManifestRead *mr, uint64 settled_version, SiftCompactCut cut)
{
	SiftTierPolicy tier;
	SiftTtlPolicy ttl;
	SiftFsmStats fs;
	bool		has_hot_parts = false;

	if (settled_version == 0 ||
		meta->manifest_version != settled_version ||
		mr->version != settled_version ||
		meta->total_dead != 0 ||
		meta->jrnl_blk != InvalidBlockNumber ||
		meta->failures_consec != 0 ||
		RelationGetNumberOfBlocks(rel) > meta->high_water ||
		sift_fsm_sweep_due(rel) ||
		sift_tier_policy_of(rel, &tier) ||
		sift_ttl_policy_of(rel, &ttl))
		return;
	for (int i = 0; i < mr->n; i++)
	{
		const SiftPartitionEntry *e = &mr->entries[i];

		if (e->l0_slab_blk != InvalidBlockNumber || e->pend_del_blk != InvalidBlockNumber ||
			e->l0_count != 0 || e->total_dead != 0)
			return;
		if (e->flags & (SIFT_PARTENTRY_HOT_ACTIVE | SIFT_PARTENTRY_HAS_HOT_PART))
			has_hot_parts = true;
	}
	fs = sift_fsm_stats_fast(rel);
	if (fs.quarantine_blocks != 0 || fs.struct_pending_blocks != 0)
		return;
	sift_maint_clean_set(&(SiftMaintCleanStamp) {
		.db = rel->rd_locator.dbOid,
		.spc = rel->rd_locator.spcOid,
		.relnum = rel->rd_locator.relNumber,
		.high_water = meta->high_water,
		.manifest_version = meta->manifest_version,
		.next_gen = meta->next_gen,
		.scope_dir_gen = meta->scope_dir_gen,
		.tier_dir_gen = meta->tier_dir_gen,
		.reusable_blocks = fsm_reusable_from_stats(&fs),
		.hot_cut = cut.at,
		.state_flags = meta->state_flags,
		.npartitions = meta->npartitions,
		.meta_free = fs.meta_free,
		.has_hot_parts = has_hot_parts,
	});
}

IndexBulkDeleteResult *
sift_f2_vacuum_run_step(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode, SiftMaintStep *step_out)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, index_vacuum_visits, count));
	const bool	full = mode == SIFT_F2_VACUUM_FULL || mode == SIFT_F2_VACUUM_MERGE_ALL;
	Relation	rel = info->index;
	SiftF2Rel  *f = sift_f2_rel(rel);
	FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
	SiftCompactCut cut = sift_f2_rel_cut(f);
	int64		hot_cut = cut.at;
	SiftManifestRead mr;
	SiftColMetaPageData meta;
	SiftErrCtx	ctx;
	SiftTailShrinkResult shrink = {0};
	SiftF2Trace tr;
	MemoryContext cx;
	uint64		written = 0,
				budget = full ? UINT64_MAX : sift_vacuum_rewrite_budget(false),
				cd_written = 0;
	bool		within = false,
				here;
	int			scopes_refreshed = 0;
	SiftMaintStep run_step = SIFT_MSTEP_DONE;
	volatile bool vac_read = false,
				vac_hold = false,
				vac_owed = false,
				vac_done = false;
	BufferAccessStrategy prev_ring;
	TimestampTz start = GetCurrentTimestamp();
	SiftColMetaPageData meta_before = sift_col_meta_read(rel);
	uint64		pass_gen_floor = Min(meta_before.next_gen, sift_lease_gen_cursor(&rel->rd_locator));
	bool		changed;
	const bool capture_cutoff = stats == NULL;

	if (stats == NULL)
		stats = palloc0(sizeof(IndexBulkDeleteResult));
	changed = stats->tuples_removed > 0 || meta_before.failures_consec > 0;
	if (info->analyze_only)
		return stats;
	if (!sift_worker_paced())
		VacuumUpdateCosts();
	sift_mem_trim_os();
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction");
	prev_ring = sift_maint_ring;
	sift_maint_ring_open();
	const bool budget_owner = AmAutoVacuumWorkerProcess() && sift_maint_step_begin();

	PG_TRY();
	{
		bool sweep_completed = false;

		if (!AmAutoVacuumWorkerProcess() || full)
			vac_hold = sift_maint_rel_vacuum_begin(RelationGetRelid(rel), capture_cutoff);
		sift_f2_trace_begin(&tr, rel, SIFT_JOB_VACUUM, info->message_level == INFO);
		sift_errctx_push(&ctx, RelationGetRelid(rel));
		sift_horizon_vacuum_read_begin(rel);
		vac_read = true;
		sift_stage_flush(rel);
		if (clean_maint_fast_path(rel, mode, changed, cut, &meta))
		{
			sift_horizon_vacuum_read_end(rel);
			vac_read = false;
			sift_f2_vac_clear_asked_rel(RelationGetRelid(rel));
			stats->num_pages = RelationGetNumberOfBlocks(rel);
			stats->num_index_tuples = meta.total_rows - meta.total_dead;
			sift_errctx_pop(&ctx);
			sift_f2_say_vacuum(&tr, info->message_level, stats->tuples_removed, false);
			sift_f2_trace_end(&tr);
			vac_done = true;
			sift_f2_pace_pay();
		}
		else
		{
		uint64		settled_version = 0;
		bool		reloc_lock_skipped = false;

		sift_horizon_vacuum_read_end(rel);
		vac_read = false;
		const uint64 reclaimed_before = sift_fsm_reclaim(rel);
		const bool	quarantine_released = !full && reclaimed_before >= SIFT_FSM_PIN_MIN_BLOCKS;

		if (reclaimed_before > 0)
			changed = true;
		{
			const bool	settle_bp = !full && sift_fsm_quarantine_backpressure(rel);

			sift_horizon_vacuum_read_begin(rel);
			vac_read = true;
			sift_stage_flush(rel);
			if (sift_f2_journal_trim(rel))
				changed = true;
			sift_f2_trace_phase(&tr, "settle");
			if (full)
				(void) sift_f2_settled_manifest(rel, &f->spec);
			else
				settle_due(rel, &f->spec, horizon, settle_bp);
			sift_horizon_vacuum_read_end(rel);
			vac_read = false;
		}
		if (sift_fsm_reclaim(rel) > 0)
			changed = true;
		{
			const bool	backpressure = !full && sift_fsm_quarantine_backpressure(rel);

			sift_horizon_vacuum_read_begin(rel);
			vac_read = true;
			sift_f2_trace_phase(&tr, "seal");
			sift_f2_vac_seal_parts(rel, horizon, NULL, &settled_version);
			if (rel->rd_index->indisvalid && sift_col_track_on(rel))
				(void) sift_f2_track_seal_step(rel, false, !AmAutoVacuumWorkerProcess(), 0);
			sift_f2_tier_maintain(rel, sift_f2_store_open(rel), horizon, false);
			mr = sift_manifest_read_range(rel, NULL, NULL);
			here = full || !hand_off(rel, &f->spec, &mr, horizon, cut, backpressure);
			sift_horizon_vacuum_read_end(rel);
			vac_read = false;
			if (here)
			{
				const bool	owe_lookup = lookup_compact_owed(rel);
				bool		compact = !owe_lookup;
				bool		compacted = !owe_lookup;
				SiftU64Set finished;

				if (owe_lookup)
				{
					MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);
					OwedCompact *c = (OwedCompact *) palloc(offsetof(OwedCompact, entries) + (Size) mr.n * sizeof(SiftPartitionEntry));

					c->n = mr.n;
					if (mr.n > 0)
						memcpy(c->entries, mr.entries, (Size) mr.n * sizeof(SiftPartitionEntry));
					MemoryContextSwitchTo(old);
					if (!sift_vacuum_defer(info, owed_lookup_compact, c))
						pfree(c);
				}

				sift_u64set_init(&finished, 0);

				uint64		planned_groups = 0;
				if (!owe_lookup)
				{
					const SiftCompactMode cmode = AmAutoVacuumWorkerProcess() ? SIFT_COMPACT_AUTOVACUUM : SIFT_COMPACT_FOREGROUND;
					for (int i = 0; i < mr.n; i++)
						planned_groups += (uint64) Max(0, sift_f2_vac_planned_groups(rel, &f->spec, &mr.entries[i], horizon, cut, backpressure, cmode, 0, NULL, NULL));
				}
				sift_f2_trace_phase_total(&tr, "compact", planned_groups);

				SiftMaintWindow *window = NULL;
				bool		parallel = false;
				int			first = 0;

				if (mode == SIFT_F2_VACUUM_MAINTAIN && mr.n > 1)
				{
					window = palloc0(sizeof(*window));
					window->horizon = horizon;
					window->cut = cut;
					window->backpressure = backpressure;
				}
				for (int i = 0; !owe_lookup && i < mr.n; i++)
				{
					const SiftPartitionEntry *entry = &mr.entries[i];
					SiftMaintStep step;

					if (window && i == first + window->n)
					{
						first = i;
						parallel = sift_maint_index_window(rel, window, entry, mr.n - i);
					}
					if (parallel)
					{
						step = window->steps[i - first];
						written += window->written[i - first];
					}
					else
						step = sift_compact_foreground(rel, &f->spec, entry, horizon, cut, cx, budget, &written,
													   mode == SIFT_F2_VACUUM_MERGE_ALL, backpressure, full ? NULL : &cd_written);
					if (step == SIFT_MSTEP_MORE)
						run_step = SIFT_MSTEP_MORE;
					else if (step == SIFT_MSTEP_BUSY && run_step != SIFT_MSTEP_MORE)
						run_step = SIFT_MSTEP_BUSY;
					else if (step == SIFT_MSTEP_DEFERRED && run_step == SIFT_MSTEP_DONE)
						run_step = SIFT_MSTEP_DEFERRED;
					if (step == SIFT_MSTEP_DONE && !backpressure && delta_work_remains(rel, &f->spec, entry))
						step = SIFT_MSTEP_DEFERRED;
					compact &= step != SIFT_MSTEP_MORE;
					compacted &= step == SIFT_MSTEP_DONE;
					if (vac_hold && step == SIFT_MSTEP_DONE && !backpressure)
						(void) sift_u64set_add(&finished, entry->part_id);
					if (!compact && (!parallel || i + 1 == first + window->n))
						break;
				}
				if (window)
					pfree(window);
				if (finished.n > 0)
					sift_maint_rel_vacuum_compacted(RelationGetRelid(rel), &finished);
				sift_u64set_free(&finished);
				sift_mem_trim_os();
				SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_COMPACTED);
				sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
				within = written < budget && compacted && !sift_maint_step_spent(sift_f2_step_budget());
				sweep_completed = within && !backpressure;
				if (run_step == SIFT_MSTEP_DONE && (written >= budget || backpressure))
					run_step = SIFT_MSTEP_MORE;
				if (within && !backpressure)
					(void) sift_compact_merge_neighbours(rel);
				else if (written >= budget)
					sift_vacuum_say_deferred(info->message_level, written);
				sift_f2_pace_pay();
				if (!sift_xid_unassignable() && !IsInParallelMode())
				{
					const bool scoped = sift_f2_scoped(rel);

					if (scoped && !backpressure)
					{
						sift_f2_trace_phase(&tr, "scope");
						scopes_refreshed = mode == SIFT_F2_VACUUM_MERGE_ALL
							? sift_f2_scope_refresh_merged(rel)
							: sift_f2_scope_refresh(rel);
					}
					else
					{
						if (scoped)
							(void) sift_f2_scope_request_refresh(rel);
						sift_f2s_bridge_prune(rel);
					}
				}
				if (within && !backpressure)
					(void) sift_compact_pack_tails(rel);
			}
		}
		within &= !sift_maint_step_spent(sift_f2_step_budget());
		bool		post_packed = false;
		if (here && within)
		{
			if (written > 0 && sift_fsm_reclaim(rel) > 0)
				changed = true;
			SiftColMetaPageData cur_meta = sift_col_meta_read(rel);
			const uint64 reusable = sift_fsm_reusable_blocks(rel);
			const bool	bloated = quarantine_released ||
				(reusable >= SIFT_FSM_PIN_MIN_BLOCKS &&
				 reusable * 100 >= (uint64) cur_meta.high_water * SIFT_TAIL_RELOCATE_PCT);
			const bool	append_work = mode == SIFT_F2_VACUUM_MAINTAIN && stats->tuples_removed == 0 &&
				meta_before.total_dead == 0 && !bloated && cd_written == 0 &&
				(written > 0 || ((cur_meta.state_flags & SIFT_META_FLAG_L0_COUNT) != 0 && cur_meta.total_l0 > 0));

			if (!append_work)
			{
				(void) sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), horizon, hot_cut, mode != SIFT_F2_VACUUM_MERGE_ALL && scopes_refreshed > 0, false,
												mode == SIFT_F2_VACUUM_MAINTAIN && !quarantine_released && cd_written == 0 ? pass_gen_floor : 0, &reloc_lock_skipped);
				if (mode == SIFT_F2_VACUUM_MAINTAIN && !sift_maint_step_spent(sift_f2_step_budget()) &&
					!sift_fsm_quarantine_backpressure(rel) && sift_f2_tail_rehome_settled(rel) &&
					sift_fsm_reusable_blocks(rel) >= 2 * SIFT_FSM_SLAB_FIRST &&
					sift_manifest_pack_due(rel))
				{
					(void) sift_fsm_reclaim(rel);
					if (sift_compact_pack_tails(rel) > 0)
					{
						sift_fsm_meta_pool_drain(rel);
						(void) sift_fsm_reclaim(rel);
						post_packed = true;
					}
				}
			}
		}
		if (here)
		{
			vac_owed = sift_vacuum_owes(info, owed_tail, NULL);
			if (!vac_owed)
			{
				sift_f2_trace_phase(&tr, "shrink");
				shrink = sift_fsm_tail_shrink(rel, false);
				if (shrink.standby_skipped || post_packed)
					sift_fsm_reclaim_maintenance(rel);
			}
		}
		if (here && within)
			sift_f2_vac_clear_asked_rel(RelationGetRelid(rel));
		(void) sift_col_open_meta(rel, &meta);
		if (rel->rd_index->indisvalid && (changed || memcmp(&meta, &meta_before, sizeof(meta)) != 0))
		{
			sift_col_meta_note_ok(rel, SIFT_JOB_VACUUM, start, false);
			(void) sift_col_open_meta(rel, &meta);
		}
		if (!AmAutoVacuumWorkerProcess() && rel->rd_index->indisvalid &&
			here && sweep_completed && run_step == SIFT_MSTEP_DONE &&
			!vac_owed && !shrink.lock_skipped && !shrink.standby_skipped && !reloc_lock_skipped &&
			!sift_xid_unassignable() && !IsInParallelMode() && !sift_maint_standby_blocks_tail())
			clean_maint_record(rel, &meta, &mr, settled_version, cut);
		pfree(mr.entries);
		stats->num_pages = RelationGetNumberOfBlocks(rel);
		stats->num_index_tuples = meta.total_rows - meta.total_dead;
		sift_errctx_pop(&ctx);
		sift_f2_say_vacuum(&tr, info->message_level, stats->tuples_removed, shrink.lock_skipped);
		sift_f2_trace_end(&tr);
		vac_done = sweep_completed;
		sift_f2_pace_pay();
		}
	}
	PG_FINALLY();
	{
		if (vac_read)
			sift_horizon_vacuum_read_end(rel);
		if (vac_hold)
			sift_maint_rel_vacuum_end(RelationGetRelid(rel), vac_done, vac_owed);
		if (budget_owner)
		{
			sift_maint_step_end();
			sift_f2_pace_reset();
		}
		sift_maint_ring = prev_ring;
		sift_colz_cctx_release();
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	if (step_out != NULL)
		*step_out = run_step;
	return stats;
}

IndexBulkDeleteResult *
sift_f2_vacuum_run(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode)
{
	return sift_f2_vacuum_run_step(info, stats, mode, NULL);
}

#ifdef SIFT_TESTING
static bool
has_sub_l2_parts(Relation rel, SiftMaintClaim *claim)
{
	bool		found = false;
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = sift_plan_cache_directory(rel);

		for (int i = 0; i < mr.n && !found; i++)
			if (claim->part_id == 0 || mr.entries[i].part_id == claim->part_id)
			{
				memcpy(claim->part_key.lo, mr.entries[i].key_lo, sizeof(claim->part_key.lo));
				int			np;
				SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

				for (int j = 0; j < np && !found; j++)
					found = parts[j].level < SIFT_MAX_PART_LEVEL;
				pfree(parts);
			}
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return found;
}

PG_FUNCTION_INFO_V1(sift_test_f2_compact_step);

/* (index, part_id, tier): one step of a worker's compaction of the partition (0: of every partition) at the tier of its request; done, more or deferred */
Datum
sift_test_f2_compact_step(PG_FUNCTION_ARGS)
{
	static const char *const names[] = {[SIFT_MSTEP_DONE] = "done", [SIFT_MSTEP_MORE] = "more", [SIFT_MSTEP_BUSY] = "busy", [SIFT_MSTEP_DEFERRED] = "deferred",
	[SIFT_MSTEP_FAILED] = "failed", [SIFT_MSTEP_GONE] = "gone"};
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
	SiftPacerTier tier = (SiftPacerTier) PG_GETARG_INT32(2);
	uint64		part_id = (uint64) PG_GETARG_INT64(1);
	SiftMaintClaim claim = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.tier = tier,.part_id = part_id};
	claim.kind = has_sub_l2_parts(rel, &claim) && tier < SIFT_TIER_P2 ? SIFT_MK_COMPACT_PART : SIFT_MK_COMPACT_L2;
	SiftMaintStep step = sift_f2_maint_step(rel, &claim);

	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(names[step]));
}
#endif
