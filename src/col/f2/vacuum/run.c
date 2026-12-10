/*
 * col/f2/vacuum/run.c - the maintenance that VACUUM, autovacuum and sift.col_maintain() ask of a sift_col index (spec 49 7.1).
 *
 * What a vacuum needs of the index before it can finish is metadata work: the stage is written, the matured extents are given back, the slabs that are due become parts, the parts
 * every inserter of which is settled are sealed. The rewriting of parts (compaction, a merge, the scope summaries, the tail of the file) is handed to the maintenance workers as
 * requests of SiftMaintShmem when an autovacuum worker runs it and there is one, so that a vacuum of the heap does not wait for it; a VACUUM someone runs, a server without the queue
 * and sift.col_maintain() do all of it here before they return, an autovacuum's within sift.vacuum_rewrite_limit.
 */
#include "postgres.h"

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
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/del/slab.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/int.h"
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

/*
 * Whether a part of the list may be sealed or have its DV settled, read without the partition lock (which only the partitions that have one take): the parts whose inserters all
 * committed are noted in sealable, which the caller frees
 */
static bool
has_unsealed(Relation rel, const SiftPartitionEntry *e, SiftXidHorizonCache *hc, SiftVacSealable **sealable, int *nsealable)
{
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		dv_due = false;

	*sealable = palloc(Max(np, 1) * sizeof(SiftVacSealable));
	*nsealable = 0;
	for (int p = 0; p < np; p++)
	{
		SiftPartDesc d = parts[p];

		if (sift_part_try_seal(rel, (uint32) e->part_id, &d, hc))
			(*sealable)[(*nsealable)++] = (SiftVacSealable) {.part_gen = d.part_gen,.header_blk = d.header_blk};
		else if (!dv_due && d.dv_blk != InvalidBlockNumber && !(d.flags & SIFT_PART_FLAG_DV_SETTLED))
		{
			(void) sift_dv_refresh_desc(rel, &d);
			dv_due = sift_dv_settle_due(&d, hc->horizon);
		}
	}
	pfree(parts);
	return dv_due || *nsealable > 0;
}

static bool
noted_sealable(const SiftVacSealable *sealable, int n, const SiftPartDesc *d)
{
	for (int k = 0; k < n; k++)
		if (sealable[k].part_gen == d->part_gen && sealable[k].header_blk == d->header_blk)
			return true;
	return false;
}

/*
 * Under the partition lock, settles the due DVs of the partition and seals the parts (either checking seal_hc directly, or accepting the parts already verified in prechecked) in one manifest commit.
 * When !all, only gens[0..ngens) are inspected (an empty selection is a no-op even when gens == NULL).
 */
void
sift_f2_vac_settle_or_seal_parts(Relation rel, const SiftPartitionEntry *cand,
								 bool all, const uint64 *gens, int ngens, bool settle_dv,
								 FullTransactionId dv_horizon, SiftXidHorizonCache *seal_hc,
								 const SiftVacSealable *prechecked, int nprechecked)
{
	SiftPartitionEntry e;
	SiftU64Set	want;
	int			np,
				nupdate = 0,
				nrelease = 0;
	SiftPartDesc *parts,
			   *update,
			   *expect;
	SiftExtent *release = NULL;

	if (!all && ngens == 0)
		return;
	LockPage(rel, SIFT_PART_LOCK_BLKNO(cand->part_id), ExclusiveLock);
	if (sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e))
	{
		parts = sift_manifest_read_parts(rel, &e, &np);
		update = palloc(Max(!all ? ngens : np, 1) * sizeof(SiftPartDesc));
		expect = palloc(Max(!all ? ngens : np, 1) * sizeof(SiftPartDesc));
		if (!all)
		{
			sift_u64set_init(&want, ngens);
			for (int i = 0; i < ngens; i++)
				(void) sift_u64set_add(&want, gens[i]);
		}
		for (int p = 0; p < np; p++)
		{
			SiftPartDesc d = parts[p];
			bool		changed = false;

			if (!all && !sift_u64set_has(&want, d.part_gen))
				continue;
			if (settle_dv && d.dv_blk != InvalidBlockNumber)
			{
				SiftPartDesc cur = d;

				(void) sift_dv_refresh_desc(rel, &cur);
				if (sift_dv_settle_due(&cur, dv_horizon))
				{
					d = cur;
					sift_dv_settle_part(rel, (uint32) e.part_id, &d, dv_horizon, &release, &nrelease);
					changed = true;
				}
			}
			if (seal_hc != NULL)
			{
				if (sift_part_try_seal(rel, (uint32) e.part_id, &d, seal_hc))
					changed = true;
			}
			else if (prechecked != NULL && sift_part_seal_due(&d, dv_horizon) && noted_sealable(prechecked, nprechecked, &d))
			{
				d.flags |= SIFT_PART_FLAG_ALL_VISIBLE;
				changed = true;
			}
			if (changed)
			{
				expect[nupdate] = parts[p];
				update[nupdate++] = d;
			}
		}
		if (nupdate > 0)
			sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e.part_id,.key_lo = e.key_lo,.update_parts = update,.expect_parts = expect,.nupdate = nupdate,.release = release,.nrelease = nrelease});
		if (!all)
			sift_u64set_free(&want);
		pfree(parts);
		pfree(update);
		pfree(expect);
		if (release != NULL)
			pfree(release);
	}
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(cand->part_id), ExclusiveLock);
}

static void
seal_partition(Relation rel, const SiftPartitionEntry *entry, SiftXidHorizonCache *hc)
{
	SiftVacSealable *sealable;
	int			nsealable;

	sift_vacuum_delay_point();
	if (has_unsealed(rel, entry, hc, &sealable, &nsealable))
		sift_f2_vac_settle_or_seal_parts(rel, entry, true, NULL, 0, true, hc->horizon, NULL, sealable, nsealable);
	pfree(sealable);
	sift_f2_pace_pay();
}

/*
 * Seals the parts of target (NULL: of every partition) whose inserters or deleters have all settled past horizon; the manifest and the parts are read under the read guard of a
 * VACUUM, so no compaction frees the extents of the parts read
 */
void
sift_f2_vac_seal_parts(Relation rel, FullTransactionId horizon, const SiftPartitionEntry *target)
{
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftXidHorizonCache hc;
		SiftPartitionEntry fresh;

		sift_xid_horizon_init(&hc, horizon);
		if (target == NULL)
		{
			SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

			for (int i = 0; i < mr.n && !sift_maint_step_spent(sift_f2_step_budget()); i++)
				seal_partition(rel, &mr.entries[i], &hc);
			pfree(mr.entries);
		}
		else if (!sift_maint_step_spent(sift_f2_step_budget()) && sift_manifest_find_entry(rel, target->part_id, target->key_lo, &fresh))
			seal_partition(rel, &fresh, &hc);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
}

/* The slabs that are due (f2_del_slab.h) become parts, the deletion vectors are consolidated; a young slab of references stays for the next row that rewrites one of its rows */
static void
settle_due(Relation rel, const SiftPartSpec *spec, FullTransactionId horizon)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	const uint64 budget = sift_f2_step_budget();

	for (int i = 0; i < mr.n && !sift_maint_step_spent(budget); i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];

		BlockNumber l0_head = sift_part_l0_head(rel, e);

		sift_vacuum_delay_point();
		if (l0_head != InvalidBlockNumber && sift_l0_href_flush_due(rel, l0_head, horizon))
			(void) sift_l0_slab_flush(rel, e->part_id, e->key_lo, spec);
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
static bool
fold_index_deltas(const SiftPartitionEntry *e, uint16 npages)
{
	uint32		ceiling = Min(SIFT_CDDIR_SOFT_FOLD_PAGES, sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES));

	return npages >= ceiling || (npages >= SIFT_COL_DELTA_FOLD_MIN_PAGES && (uint64) npages * BLCKSZ * SIFT_COMPACT_L2_SHARE >= e->total_bytes);
}

typedef enum IndexDeltaFold
{
	INDEX_DELTA_BATCH,
	INDEX_DELTA_FOLD_AGG,
	INDEX_DELTA_FOLD_ALL
} IndexDeltaFold;

/* IndexVacuumInfo omits FREEZE. */
static IndexDeltaFold
index_delta_fold(SiftCompactMode mode)
{
	if (mode != SIFT_COMPACT_FOREGROUND)
		return INDEX_DELTA_BATCH;
	if (ActivePortal == NULL || ActivePortal->commandTag != CMDTAG_VACUUM)
		return INDEX_DELTA_FOLD_AGG;
	VacuumStmt *vac = castNode(VacuumStmt, linitial_node(PlannedStmt, ActivePortal->stmts)->utilityStmt);

	foreach_node(DefElem, opt, vac->options)
		if (strcmp(opt->defname, "freeze") == 0 && defGetBoolean(opt))
			return INDEX_DELTA_FOLD_ALL;
	return INDEX_DELTA_FOLD_AGG;
}

static uint64
compact_plan_budget(uint64 budget)
{
	const uint64 mem_budget = sift_maint_worker_budget_bytes(4, 1);
	const uint64 output_budget = sift_f2_vac_output_budget();

	return Min(Min(mem_budget, budget), output_budget);
}

static SiftCompactGroup *
plan_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np,
			   FullTransactionId horizon, SiftCompactCut cut, IndexDeltaFold fold, bool keep_dead,
			   SiftCompactMode mode, uint64 budget, int *ngroups, bool *settle_deltas)
{
	uint64	   *folds;
	SiftCompactChain chain;
	SiftCompactGroup *groups;

	*settle_deltas = false;
	folds = palloc(Max(np, 1) * sizeof(uint64));
	chain = (SiftCompactChain) {.fold_gens = folds,.l0_crowded = e->l0_count >= 2 && sift_f2_l0_crowded(rel),.keep_dead = keep_dead,.mode = mode};
	if (sift_worker_paced() || AmAutoVacuumWorkerProcess())
	{
		double		dead_share = e->total_rows > 0 ? (double) e->total_dead / e->total_rows : 0;
		TimestampTz built = sift_maint_last_run(RelationGetRelid(rel), SIFT_MK_BUILD);

		chain.defer_l2_tiered = e->total_bytes >= 4 * 1024 * 1024 &&
			(dead_share < 0.10 || e->total_bytes * dead_share < 4 * 1024 * 1024 ||
			 GetCurrentTimestamp() - built < 60 * USECS_PER_SEC);
	}

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
	{
		SiftColDeltaAnchor anchor = sift_manifest_read_col_delta(rel, e);

		*settle_deltas = fold != INDEX_DELTA_FOLD_ALL && rel->rd_rel->relkind == RELKIND_INDEX &&
			spec->preagg_decl == NULL && spec->kll == NULL && !fold_index_deltas(e, anchor.npages) &&
			!(fold == INDEX_DELTA_FOLD_AGG && sift_derived_has_preagg(rel));
		if (!*settle_deltas)
			chain.nfold = sift_col_delta_fold_gens(rel, e, parts, np, horizon, fold != INDEX_DELTA_BATCH, folds, 0);
		chain.dirty_time = anchor.flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
	}
	chain.ranges = sift_compact_ranges_begin(rel, (uint32) e->part_id, spec, parts, np);
	groups = sift_compact_plan_chained_cut(parts, np, budget, &cut, &chain, ngroups);
	sift_compact_ranges_end(chain.ranges);
	pfree(folds);
	return groups;
}

/* The groups the plan of the partition has now */
static int
planned_groups(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
			   SiftCompactCut cut, bool keep_dead, SiftCompactMode mode, bool *settle)
{
	int			np,
				ngroups;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		settle_deltas;
	SiftCompactGroup *groups = plan_partition(rel, spec, e, parts, np, horizon, cut, index_delta_fold(mode), keep_dead, mode,
											  compact_plan_budget(UINT64_MAX), &ngroups, &settle_deltas);

	for (int k = 0; k < ngroups; k++)
		pfree(groups[k].gens);
	pfree(groups);
	pfree(parts);
	if (settle != NULL)
		*settle = settle_deltas;
	return ngroups;
}

/*
 * The groups of one partition, compacted in the order of the plan while the bytes written stay under budget (and, in a worker, while the pacer does not ask it to yield); the bytes written are
 * added to *written. A worker asks the pacer once its step has written: a higher tier that waits for a worker (of another database, say) would otherwise send every turn of this one back
 * with nothing done. MORE: groups remain after compaction made progress, or after the budget or pacer stopped a step that wrote outputs. DEFERRED: earlier work exhausted the budget
 * before compaction wrote, a group found an unsettled deletion, or the partition is under another compaction (BUSY, the shorter wait, when it holds SIFT_COMPACT_L0_FANOUT level-0 parts).
 */
static int
group_old_descs(const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, SiftPartDesc *out)
{
	int			n = 0;

	for (int i = 0; i < ngens; i++)
		for (int j = 0; j < np; j++)
			if (parts[j].part_gen == gens[i])
			{
				out[n++] = parts[j];
				break;
			}
	return n;
}

static int
group_clean_l0(Relation rel, const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, FullTransactionId horizon, uint64 *out)
{
	int			n = 0;

	for (int i = 0; i < ngens; i++)
		for (int j = 0; j < np; j++)
			if (parts[j].part_gen == gens[i])
			{
				if (parts[j].level == 0)
				{
					SiftPartDesc d = parts[j];

					if (d.dv_blk != InvalidBlockNumber)
						(void) sift_dv_refresh_desc(rel, &d);
					if (d.dv_blk == InvalidBlockNumber ||
						(FullTransactionIdIsValid(d.dv_max_xid) ? FullTransactionIdPrecedes(d.dv_max_xid, horizon) : (d.flags & SIFT_PART_FLAG_DV_SETTLED) != 0))
						out[n++] = gens[i];
				}
				break;
			}
	return n;
}

bool
sift_f2_vac_compact_group(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np,
						  const uint64 *gens, int ngens, bool join, bool keep_level, bool keep_dead, bool scoped, FullTransactionId horizon, SiftCompactCut cut,
						  MemoryContext cx, SiftCompactResult *res, bool *progress)
{
	int			bslot = -1;
	bool		ok = false;
	MemoryContext tmp = NULL,
				old = NULL;

	if (cx != NULL)
		old = MemoryContextSwitchTo(cx);
	else
	{
		tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift vacuum compaction");
		old = MemoryContextSwitchTo(tmp);
	}
	if (scoped && ngens > 0)
	{
		SiftPartDesc *old_descs = palloc((Size) ngens * sizeof(SiftPartDesc));
		int			nold = group_old_descs(parts, np, gens, ngens, old_descs);

		if (nold == ngens)
			bslot = sift_f2s_bridge_begin(rel, e->part_id, old_descs, nold);
		pfree(old_descs);
	}
	PG_TRY();
	{
		ok = sift_partition_compact_opts(rel, e->part_id, e->key_lo, gens, ngens, spec, cut, horizon, join, keep_level, keep_dead, res);
	}
	PG_CATCH();
	{
		if (scoped)
			sift_f2s_bridge_abort(bslot);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (!ok)
	{
		if (scoped)
			sift_f2s_bridge_abort(bslot);
		MemoryContextSwitchTo(old);
		if (tmp != NULL)
			MemoryContextDelete(tmp);
		else
			MemoryContextReset(cx);
		return false;
	}
	if (scoped)
		sift_f2s_bridge_finish(bslot, rel, e->part_id, e->key_lo, res, parts, np);
	if (progress != NULL)
		*progress |= res->promoted || res->dead_dropped > 0 || res->aborted_dropped > 0 || (res->nparts_out > 0 && res->nparts_out < ngens);
	MemoryContextSwitchTo(old);
	if (tmp != NULL)
	{
		MemoryContextDelete(tmp);
		sift_colz_cctx_release();
		sift_mem_trim_os();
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
			(sift_worker_paced() && *written > 0 && sift_pacer_should_yield(SIFT_TIER_P1, GetCurrentTimestamp())))
		{
			result = SIFT_MSTEP_MORE;
			break;
		}
		sift_vacuum_delay_point();
		if (sift_f2_vac_compact_group(rel, spec, e, parts, np, &gens[i], 1, false, true, keep_dead, scoped, horizon, cut, cx, &res, progress))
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

SiftMaintStep
sift_f2_vac_compact_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget, uint64 *written,
							  const SiftMaintClaim *paced, bool all, bool l0_only, bool keep_dead, bool *progress)
{
	int			np,
				ngroups;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		settle_deltas = false;
	const SiftCompactMode mode = paced != NULL ? (paced->kind == SIFT_MK_COMPACT_L2 ? SIFT_COMPACT_BACKGROUND : SIFT_COMPACT_LIGHT) :
		AmAutoVacuumWorkerProcess() ? SIFT_COMPACT_AUTOVACUUM : SIFT_COMPACT_FOREGROUND;
	const uint64 spent = sift_maint_step_active() ? sift_maint_step_bytes() : 0;
	const uint64 full_budget = compact_plan_budget(budget);
	const uint64 plan_budget = spent > 0 ? Min(full_budget, rewrite_output_budget(spent)) : full_budget;
	SiftCompactGroup *groups = all ? sift_compact_plan_all_cut(parts, np, sift_maint_worker_budget_bytes(4, 1), &cut, &ngroups) :
		plan_partition(rel, spec, e, parts, np, horizon, cut, index_delta_fold(mode), keep_dead, mode, plan_budget, &ngroups, &settle_deltas);
	SiftMaintStep r = SIFT_MSTEP_DONE;
	const bool	scoped = ngroups > 0 && sift_f2s_bridge_needed(rel);

	if (!all && ngroups == 0 && plan_budget < full_budget &&
		planned_groups(rel, spec, e, horizon, cut, keep_dead, mode, NULL) > 0)
		return paced != NULL && *written == 0 ? SIFT_MSTEP_DEFERRED : SIFT_MSTEP_MORE;
	if (ngroups == 0 && settle_deltas && !l0_only && !sift_maint_step_spent(sift_f2_step_budget()))
		(void) sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);
	for (int k = 0; k < ngroups; k++)
	{
		SiftCompactResult res = {0};
		bool		ok;

		if (l0_only && !sift_compact_drains_l0(parts, np, &groups[k], e->l0_count, keep_dead))
		{
			if (paced != NULL && r == SIFT_MSTEP_DONE)
			{
				sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
				r = SIFT_MSTEP_DEFERRED;
			}
			continue;
		}
		if (*written >= budget || (paced != NULL && *written > 0 && sift_pacer_should_yield(paced->tier, GetCurrentTimestamp())) ||
			!sift_f2_vac_can_rewrite(groups[k].output_bytes, groups[k].n))
			return paced != NULL && *written == 0 && !*progress ?
				(r == SIFT_MSTEP_DONE ? SIFT_MSTEP_DEFERRED : r) : SIFT_MSTEP_MORE;
		sift_vacuum_delay_point();
		sift_maint_stage(SIFT_PHASE_WRITE, k, ngroups);
		ok = sift_f2_vac_compact_group(rel, spec, e, parts, np, groups[k].gens, groups[k].n, groups[k].join, groups[k].keep_level, keep_dead, scoped, horizon, cut, cx, &res, progress);
		/* When one young L0 part holds an unsettled delete, still drain the clean settled L0 subset so burst writes do not starve */
		if (!ok && paced != NULL && !groups[k].join && groups[k].n > SIFT_COMPACT_L0_FANOUT)
		{
			SiftPartitionEntry fresh;

			if (sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh))
			{
				int			fnp;
				SiftPartDesc *fparts = sift_manifest_read_parts(rel, &fresh, &fnp);
				uint64	   *clean = palloc((Size) groups[k].n * sizeof(uint64));
				int			nclean = group_clean_l0(rel, fparts, fnp, groups[k].gens, groups[k].n, horizon, clean);

				if (nclean >= SIFT_COMPACT_L0_FANOUT && nclean < groups[k].n)
					ok = sift_f2_vac_compact_group(rel, spec, &fresh, fparts, fnp, clean, nclean, false, false, keep_dead, scoped, horizon, cut, cx, &res, progress);
			}
		}
		if (!ok && paced != NULL)
			sift_maint_skip(SIFT_SKIP_UNSETTLED_DV);
		if (!ok)
			r = e->l0_count >= SIFT_COMPACT_L0_FANOUT ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DEFERRED;
		*written += res.bytes_out;
		sift_f2_trace_step(1, res.bytes_out);
		MemoryContextReset(cx);
		sift_f2_pace_pay();
	}
	if (r == SIFT_MSTEP_DONE && paced != NULL)
	{
		SiftPartitionEntry fresh;

		if (sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh))
		{
			if (*progress && planned_groups(rel, spec, &fresh, horizon, cut, keep_dead, mode, NULL) > 0)
				r = SIFT_MSTEP_MORE;
			else if (mode == SIFT_COMPACT_LIGHT && !l0_only &&
					 planned_groups(rel, spec, &fresh, horizon, cut, keep_dead, SIFT_COMPACT_BACKGROUND, NULL) > 0)
				(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_L2, fresh.part_id);
		}
	}
	return r;
}

static bool
delta_work_remains(Relation rel, const SiftPartitionEntry *partition)
{
	SiftPartitionEntry entry;

	return sift_manifest_find_entry(rel, partition->part_id, partition->key_lo, &entry) &&
		sift_manifest_read_col_delta(rel, &entry).delta_head_blkno != InvalidBlockNumber;
}

static SiftMaintStep
compact_foreground(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *initial, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget,
				   uint64 *written, bool all, bool l0_only, uint64 *cd_written)
{
	MemoryContext plan_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction plan");
	SiftPartitionEntry e;
	SiftMaintStep step = SIFT_MSTEP_DONE;
	bool		progress = false;

	LockPage(rel, SIFT_COMPACT_LOCK_BLKNO(initial->part_id), ExclusiveLock);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (cd_written != NULL && sift_manifest_find_entry(rel, initial->part_id, initial->key_lo, &e) &&
			(e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 &&
			sift_manifest_read_col_delta(rel, &e).npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES)
			step = sift_f2_vac_fold_high_cd(rel, spec, &e, horizon, cut, cx, cd_written, false, &progress);
		while (step == SIFT_MSTEP_DONE)
		{
			MemoryContext old = MemoryContextSwitchTo(plan_cx);

			progress = false;
			if (sift_manifest_find_entry(rel, initial->part_id, initial->key_lo, &e))
				step = sift_f2_vac_compact_partition(rel, spec, &e, horizon, cut, cx, budget, written, NULL, all, l0_only, false, &progress);
			MemoryContextSwitchTo(old);
			MemoryContextReset(plan_cx);
			if (!progress)
				break;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
		UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(initial->part_id), ExclusiveLock);
	}
	PG_END_TRY();
	MemoryContextDelete(plan_cx);
	return step;
}

/* A base part the relocation rewrote has a generation its projection parts are not linked to: they are linked again here, not by the next maintenance */
static void
relocate_tail(Relation rel, FullTransactionId horizon, int64 hot_cut, bool skip_scope)
{
	sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), horizon, hot_cut, skip_scope, false);
	sift_derived_request_for_base(rel);
}

/* The blocks a compaction freed wait in the quarantine for the readers of the manifest it replaced: the first cut frees them, so that the holders at the end of the file have room to move into */
SiftTailShrinkResult
sift_f2_vac_shrink_tail(Relation rel, FullTransactionId horizon, int64 hot_cut)
{
	sift_maint_stage(SIFT_PHASE_TRUNCATE, 0, 2);
	SiftTailShrinkResult shrink = sift_fsm_tail_shrink(rel, false);

	if (shrink.standby_skipped)
		return shrink;
	sift_maint_stage(SIFT_PHASE_RELOCATE, 0, 0);
	relocate_tail(rel, horizon, hot_cut, false);
	sift_maint_stage(SIFT_PHASE_TRUNCATE, 1, 2);
	return sift_fsm_tail_shrink(rel, false);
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
		int			ngroups = planned_groups(rel, spec, e, horizon, cut, false, SIFT_COMPACT_AUTOVACUUM, &settle_deltas);

		if (sift_part_l0_head(rel, e) != InvalidBlockNumber && !sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id))
			return false;
		if (sift_f2_vac_has_high_cd(rel, e) || (ngroups > 0 && e->l0_count >= SIFT_COMPACT_L0_FANOUT) ||
			((ngroups > 0 || settle_deltas) &&
			 planned_groups(rel, spec, e, horizon, cut, false, SIFT_COMPACT_BACKGROUND, NULL) > 0))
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
		SiftMaintStep step = compact_foreground(rel, &f->spec, &c->entries[i], horizon, cut, cx,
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
	relocate_tail(rel, sift_standby_safe_horizon(rel, false), sift_f2_hot_cut(sift_f2_rel(rel)), skip_scope);
	(void) sift_fsm_tail_shrink(rel, false);
}

IndexBulkDeleteResult *
sift_f2_vacuum_run(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, SiftF2VacuumMode mode)
{
	const bool	full = mode != SIFT_F2_VACUUM_CLEANUP;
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
	volatile bool vac_read = false,
				vac_hold = false,
				vac_owed = false,
				vac_done = false;
	BufferAccessStrategy prev_ring;
	TimestampTz start = GetCurrentTimestamp();
	SiftColMetaPageData meta_before = sift_col_meta_read(rel);
	bool		changed;
	const bool capture_cutoff = stats == NULL;

	if (stats == NULL)
		stats = palloc0(sizeof(IndexBulkDeleteResult));
	changed = stats->tuples_removed > 0 || meta_before.failures_consec > 0;
	if (info->analyze_only)
		return stats;
	if (!sift_worker_paced())
		VacuumUpdateCosts();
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
		if (sift_f2_journal_trim(rel))
			changed = true;
		sift_f2_trace_phase(&tr, "settle");
		if (full)
			(void) sift_f2_settled_manifest(rel, &f->spec);
		else
			settle_due(rel, &f->spec, horizon);
		sift_horizon_vacuum_read_end(rel);
		vac_read = false;
		if (sift_fsm_reclaim(rel) > 0)
			changed = true;
		{
			const bool	backpressure = !full && sift_fsm_quarantine_backpressure(rel);

			sift_horizon_vacuum_read_begin(rel);
			vac_read = true;
			mr = sift_manifest_read_range(rel, NULL, NULL);
			sift_f2_trace_phase(&tr, "seal");
			sift_f2_vac_seal_parts(rel, horizon, NULL);
			if (rel->rd_index->indisvalid && sift_col_track_on(rel))
				(void) sift_f2_track_seal_step(rel, false, !AmAutoVacuumWorkerProcess(), 0);
			sift_f2_tier_maintain(rel, sift_f2_store_open(rel), horizon, false);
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

				sift_f2_trace_phase(&tr, "compact");

				for (int i = 0; i < mr.n; i++)
				{
					if (compact)
					{
						const SiftPartitionEntry *entry = &mr.entries[i];
						SiftMaintStep step = compact_foreground(rel, &f->spec, entry, horizon, cut, cx, budget, &written,
															  mode == SIFT_F2_VACUUM_MERGE_ALL, backpressure, full ? NULL : &cd_written);

						if (step == SIFT_MSTEP_DONE && !backpressure && delta_work_remains(rel, entry))
							step = SIFT_MSTEP_DEFERRED;
						compact = step != SIFT_MSTEP_MORE;
						compacted &= step == SIFT_MSTEP_DONE;
						if (vac_hold && step == SIFT_MSTEP_DONE && !backpressure)
							(void) sift_u64set_add(&finished, entry->part_id);
					}
				}
				if (finished.n > 0)
					sift_maint_rel_vacuum_compacted(RelationGetRelid(rel), &finished);
				sift_u64set_free(&finished);
				SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_COMPACTED);
				sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
				within = written < budget && compacted && !sift_maint_step_spent(sift_f2_step_budget());
				sweep_completed = within && !backpressure;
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
		if (here && within)
			relocate_tail(rel, horizon, hot_cut, mode != SIFT_F2_VACUUM_MERGE_ALL && scopes_refreshed > 0);
		if (here)
		{
			vac_owed = sift_vacuum_owes(info, owed_tail, NULL);
			if (!vac_owed)
			{
				sift_f2_trace_phase(&tr, "shrink");
				shrink = sift_fsm_tail_shrink(rel, false);
			}
		}
		if (here && within)
			sift_f2_vac_clear_asked_rel(RelationGetRelid(rel));
		pfree(mr.entries);
		(void) sift_col_open_meta(rel, &meta);
		if (rel->rd_index->indisvalid && (changed || memcmp(&meta, &meta_before, sizeof(meta)) != 0))
		{
			sift_col_meta_note_ok(rel, SIFT_JOB_VACUUM, start, false);
			(void) sift_col_open_meta(rel, &meta);
		}
		stats->num_pages = RelationGetNumberOfBlocks(rel);
		stats->num_index_tuples = meta.total_rows - meta.total_dead;
		sift_errctx_pop(&ctx);
		sift_f2_say_vacuum(&tr, info->message_level, stats->tuples_removed, shrink.lock_skipped);
		sift_f2_trace_end(&tr);
		vac_done = sweep_completed;
		sift_f2_pace_pay();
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
	return stats;
}

#ifdef SIFT_TESTING
static bool
has_sub_l2_parts(Relation rel, uint64 part_id)
{
	bool		found = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = sift_plan_cache_directory(rel);

		for (int i = 0; i < mr.n && !found; i++)
			if (part_id == 0 || mr.entries[i].part_id == part_id)
			{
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
	SiftMaintKind kind = tier >= SIFT_TIER_P2 || !has_sub_l2_parts(rel, part_id) ? SIFT_MK_COMPACT_L2 : SIFT_MK_COMPACT_PART;
	SiftMaintClaim claim = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = kind,.tier = tier,.part_id = part_id};
	SiftMaintStep step = sift_f2_maint_step(rel, &claim);

	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(names[step]));
}
#endif
