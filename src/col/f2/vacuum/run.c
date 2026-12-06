/*
 * col/f2/vacuum/run.c - the maintenance that VACUUM, autovacuum and sift.col_maintain() ask of a sift_col index (spec 49 7.1).
 *
 * What a vacuum needs of the index before it can finish is metadata work: the stage is written, the matured extents are given back, the slabs that are due become parts, the parts
 * every inserter of which is settled are sealed. The rewriting of parts (compaction, a merge, the scope summaries, the tail of the file) is handed to the maintenance workers as
 * requests of SiftMaintShmem when an autovacuum worker runs it and there is one, so that a vacuum of the heap does not wait for it; a VACUUM someone runs, a server without the queue
 * and sift.col_maintain() do all of it here before they return, an autovacuum's within sift.vacuum_rewrite_limit.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/transam.h"
#include "access/xact.h"
#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/stats.h"
#include "col/f2/cache.h"
#include "col/f2/journal.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/f2.h"
#include "col/f2/del/slab.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/pg.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/cachebudget.h"
#include "core/maint/pace.h"
#include "core/f2/progress.h"
#include "core/f2/fsm/fsm.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"

/* A part of the list found sealable before the partition lock: the same part (its generation and header) is sealed under it */
typedef struct Sealable
{
	uint64		part_gen;
	BlockNumber header_blk;
} Sealable;

/*
 * Whether a part of the list may be sealed or have its DV settled, read without the partition lock (which only the partitions that have one take): the parts whose inserters all
 * committed are noted in sealable, which the caller frees
 */
static bool
has_unsealed(Relation rel, const SiftPartitionEntry *e, SiftXidHorizonCache *hc, Sealable **sealable, int *nsealable)
{
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		dv_due = false;

	*sealable = palloc(Max(np, 1) * sizeof(Sealable));
	*nsealable = 0;
	for (int p = 0; p < np; p++)
	{
		SiftPartDesc d = parts[p];

		if (sift_part_try_seal(rel, (uint32) e->part_id, &d, hc))
			(*sealable)[(*nsealable)++] = (Sealable) {.part_gen = d.part_gen,.header_blk = d.header_blk};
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
noted_sealable(const Sealable *sealable, int n, const SiftPartDesc *d)
{
	for (int k = 0; k < n; k++)
		if (sealable[k].part_gen == d->part_gen && sealable[k].header_blk == d->header_blk)
			return true;
	return false;
}

/* Under the partition lock, settles the due DVs of the partition and seals the parts noted sealable that are still the same */
static void
seal_noted(Relation rel, const SiftPartitionEntry *entry, FullTransactionId horizon, const Sealable *sealable, int nsealable)
{
	SiftPartitionEntry e;
	int			np,
				nsealed = 0,
				nrelease = 0;
	SiftPartDesc *parts,
			   *sealed,
			   *expect;
	SiftExtent *release = NULL;

	LockPage(rel, SIFT_PART_LOCK_BLKNO(entry->part_id), ExclusiveLock);
	if (sift_manifest_find_entry(rel, entry->part_id, entry->key_lo, &e))
	{
		parts = sift_manifest_read_parts(rel, &e, &np);
		sealed = palloc(Max(np, 1) * sizeof(SiftPartDesc));
		expect = palloc(Max(np, 1) * sizeof(SiftPartDesc));
		for (int p = 0; p < np; p++)
		{
			SiftPartDesc d = parts[p];
			bool		changed = false;

			if (d.dv_blk != InvalidBlockNumber && !(d.flags & SIFT_PART_FLAG_DV_SETTLED))
			{
				SiftPartDesc cur = d;

				(void) sift_dv_refresh_desc(rel, &cur);
				if (sift_dv_settle_due(&cur, horizon))
				{
					d = cur;
					sift_dv_settle_part(rel, (uint32) e.part_id, &d, horizon, &release, &nrelease);
					changed = true;
				}
			}
			if (sift_part_seal_due(&d, horizon) && noted_sealable(sealable, nsealable, &d))
			{
				d.flags |= SIFT_PART_FLAG_ALL_VISIBLE;
				changed = true;
			}
			if (changed)
			{
				expect[nsealed] = parts[p];
				sealed[nsealed++] = d;
			}
		}
		if (nsealed > 0)
			sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e.part_id,.key_lo = e.key_lo,.update_parts = sealed,.expect_parts = expect,.nupdate = nsealed,.release = release,.nrelease = nrelease});
		pfree(parts);
		pfree(sealed);
		pfree(expect);
		if (release != NULL)
			pfree(release);
	}
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(entry->part_id), ExclusiveLock);
}

static void
seal_partition(Relation rel, const SiftPartitionEntry *entry, SiftXidHorizonCache *hc)
{
	Sealable   *sealable;
	int			nsealable;

	sift_vacuum_delay_point();
	if (has_unsealed(rel, entry, hc, &sealable, &nsealable))
		seal_noted(rel, entry, hc->horizon, sealable, nsealable);
	pfree(sealable);
}

/*
 * Seals the parts of partition part_id (0: of every partition) whose inserters or deleters have all settled past horizon; the manifest and the parts are read under the read guard of a
 * VACUUM, so no compaction frees the extents of the parts read
 */
static void
seal_parts(Relation rel, FullTransactionId horizon, uint64 part_id)
{
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
		SiftXidHorizonCache hc;

		sift_xid_horizon_init(&hc, horizon);
		for (int i = 0; i < mr.n; i++)
			if (part_id == 0 || mr.entries[i].part_id == part_id)
				seal_partition(rel, &mr.entries[i], &hc);
		pfree(mr.entries);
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

	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];

		sift_vacuum_delay_point();
		if (e->l0_slab_blk != InvalidBlockNumber && sift_l0_href_flush_due(rel, e->l0_slab_blk, horizon))
			(void) sift_l0_slab_flush(rel, e->part_id, e->key_lo, spec);
		(void) sift_dv_consolidate(rel, e->part_id, e->key_lo);
	}
	pfree(mr.entries);
}

/*
 * The groups the plan makes for a partition: with the parts its column-delta chain has records for, when the chain is long enough to fold (SIFT_COL_DELTA_FOLD_PAGES) or the VACUUM someone runs leaves
 * none; all: every part (a forced merge)
 */
bool
sift_f2_l0_crowded(Relation rel)
{
	SiftManifestRead mr = sift_plan_cache_directory(rel);
	const bool	crowded = sift_compact_l0_crowded(mr.entries, mr.n);

	pfree(mr.entries);
	return crowded;
}

static SiftCompactGroup *
plan_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np, FullTransactionId horizon, SiftCompactCut cut, bool fold_short, bool all, int *ngroups)
{
	uint64	   *folds;
	SiftCompactChain chain;
	SiftCompactGroup *groups;

	if (all)
		return sift_compact_plan_all_cut(parts, np, sift_maint_worker_budget_bytes(4, 1), &cut, ngroups);
	folds = palloc(Max(np, 1) * sizeof(uint64));
	chain = (SiftCompactChain) {.fold_gens = folds,.l0_crowded = e->l0_count >= 2 && sift_f2_l0_crowded(rel)};

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
	{
		chain.nfold = sift_col_delta_fold_gens(rel, e, parts, np, horizon, fold_short, folds, 0);
		chain.dirty_time = sift_manifest_read_col_delta(rel, e).flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
	}
	groups = sift_compact_plan_chained_cut(parts, np, sift_maint_worker_budget_bytes(4, 1), &cut, &chain, ngroups);
	pfree(folds);
	return groups;
}

/* The groups the plan of the partition has now */
static int
planned_groups(Relation rel, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut)
{
	int			np,
				ngroups;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	SiftCompactGroup *groups = plan_partition(rel, e, parts, np, horizon, cut, false, false, &ngroups);

	for (int k = 0; k < ngroups; k++)
		pfree(groups[k].gens);
	pfree(groups);
	pfree(parts);
	return ngroups;
}

/* Whether the plan of the partition, as the groups it wrote left it, has a group: what a worker that wrote asks a second step for */
static bool
replan_due(Relation rel, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut)
{
	SiftPartitionEntry fresh;

	return sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh) && planned_groups(rel, &fresh, horizon, cut) > 0;
}

/*
 * The groups of one partition, compacted in the order of the plan while the bytes written stay under budget (and, in a worker, while the pacer does not ask it to yield); the bytes written are
 * added to *written. A worker asks the pacer once its step has written: a higher tier that waits for a worker (of another database, say) would otherwise send every turn of this one back
 * with nothing done. MORE: the budget or the pacer stopped it with groups left, or (in a worker) the groups it wrote leave parts to be planned again, as the plan makes one group of a tier, as
 * many parts as the budget holds; DEFERRED: a group found a deletion that is not settled, or the partition under another compaction, and is planned again by a later step (BUSY, the
 * shorter wait, when the partition holds SIFT_COMPACT_L0_FANOUT level-0 parts or more).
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

static bool
run_compact_group(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, bool join, bool scoped,
				  FullTransactionId horizon, SiftCompactCut cut, SiftCompactResult *res, bool *progress)
{
	int			bslot = -1;
	bool		ok = false;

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
		ok = (join ? sift_partition_join_cut_online : sift_partition_cut_online) (rel, e->part_id, e->key_lo, gens, ngens, spec, cut, horizon, res);
	}
	PG_CATCH();
	{
		sift_f2s_bridge_abort(bslot);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (!ok)
	{
		sift_f2s_bridge_abort(bslot);
		return false;
	}
	sift_f2s_bridge_finish(bslot, rel, e->part_id, e->key_lo, res, parts, np);
	if (progress != NULL)
		*progress |= res->promoted || res->dead_dropped > 0 || res->aborted_dropped > 0 || (res->nparts_out > 0 && res->nparts_out < ngens);
	return true;
}

static int	compact_tier_for(const SiftPartitionEntry *e);
static bool request_compact(Relation rel, const SiftPartitionEntry *e);

static SiftMaintStep
compact_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget, uint64 *written, const SiftMaintClaim *paced,
				  bool all, bool *progress)
{
	int			np,
				ngroups;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	SiftCompactGroup *groups = plan_partition(rel, e, parts, np, horizon, cut, paced == NULL && !AmAutoVacuumWorkerProcess(), all, &ngroups);
	SiftMaintStep r = SIFT_MSTEP_DONE;
	uint64		before = *written;
	const bool	scoped = sift_f2_scoped(rel);

	for (int k = 0; k < ngroups; k++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		SiftCompactResult res;
		bool		ok;

		if (*written >= budget || (paced != NULL && *written > 0 && sift_pacer_should_yield(paced->tier, GetCurrentTimestamp())))
		{
			MemoryContextSwitchTo(old);
			return SIFT_MSTEP_MORE;
		}
		sift_vacuum_delay_point();
		ok = run_compact_group(rel, spec, e, parts, np, groups[k].gens, groups[k].n, groups[k].join, scoped, horizon, cut, &res, progress);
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
					ok = run_compact_group(rel, spec, &fresh, fparts, fnp, clean, nclean, false, scoped, horizon, cut, &res, progress);
			}
		}
		if (!ok && paced != NULL)
			sift_maint_skip(SIFT_SKIP_UNSETTLED_DV);
		if (!ok)
			r = e->l0_count >= SIFT_COMPACT_L0_FANOUT ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DEFERRED;
		*written += res.bytes_out;
		sift_f2_trace_step(1, res.bytes_out);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		sift_f2_pace_pay();
	}
	if (r == SIFT_MSTEP_DONE && paced != NULL && *written > before && replan_due(rel, e, horizon, cut))
	{
		SiftPartitionEntry fresh;

		if (paced->tier < SIFT_TIER_P2 && sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh) &&
			compact_tier_for(&fresh) >= SIFT_TIER_P2 && sift_pacer_defer(SIFT_TIER_P2, RelationGetRelid(rel)))
			(void) request_compact(rel, &fresh);
		else
			r = SIFT_MSTEP_MORE;
	}
	return r;
}

static SiftMaintStep
compact_foreground(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *initial, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 budget,
				   uint64 *written, bool all)
{
	MemoryContext plan_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction plan");
	SiftPartitionEntry e;
	SiftMaintStep step = SIFT_MSTEP_DONE;
	bool		progress;

	LockPage(rel, SIFT_COMPACT_LOCK_BLKNO(initial->part_id), ExclusiveLock);
	do
	{
		MemoryContext old = MemoryContextSwitchTo(plan_cx);

		progress = false;
		if (sift_manifest_find_entry(rel, initial->part_id, initial->key_lo, &e))
			step = compact_partition(rel, spec, &e, horizon, cut, cx, budget, written, NULL, all, &progress);
		MemoryContextSwitchTo(old);
		MemoryContextReset(plan_cx);
	} while (progress && step == SIFT_MSTEP_DONE);
	UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(initial->part_id), ExclusiveLock);
	MemoryContextDelete(plan_cx);
	return step;
}

static void
refresh_projections(Relation rel)
{
	(void) sift_proj_refresh(rel, sift_f2_store_open(rel));
}

/* A base part the relocation rewrote has a generation its projection parts are not linked to: they are linked again here, not by the next maintenance */
static void
relocate_tail(Relation rel, FullTransactionId horizon, int64 hot_cut, bool skip_scope)
{
	sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), horizon, hot_cut, skip_scope);
	refresh_projections(rel);
}

/* The blocks a compaction freed wait in the quarantine for the readers of the manifest it replaced: the first cut frees them, so that the holders at the end of the file have room to move into */
static SiftTailShrinkResult
shrink_tail(Relation rel, FullTransactionId horizon, int64 hot_cut)
{
	(void) sift_fsm_tail_shrink(rel, false);
	relocate_tail(rel, horizon, hot_cut, false);
	return sift_fsm_tail_shrink(rel, false);
}

/*
 * What the transaction asks of the queue is asked when it has committed: a worker that starts at once finds the rows its statement deleted or wrote still in doubt, and its step does nothing but
 * come back later. What the transaction that aborts asked is not asked. A prepared transaction asks at PREPARE: nothing of it is left in the backend for COMMIT PREPARED to ask, and the step
 * that finds its rows still in doubt comes back for them.
 */
static List *asked;
static HTAB *asked_set;
static MemoryContext asked_cx;

typedef struct AskedKey
{
	Oid			rel;
	int32		kind;
	uint64		part_id;
} AskedKey;

static void
ask_queue(XactEvent event, void *arg pg_attribute_unused())
{
	if (asked == NIL || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE))
		return;
	if (event != XACT_EVENT_ABORT)
		foreach_ptr(SiftMaintReq, req, asked)
		{
			SiftMaintEnq res = sift_maint_enqueue_here(req);

			if (res == SIFT_ENQ_QUEUED || res == SIFT_ENQ_UPGRADED || res == SIFT_ENQ_EVICTED)
				sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		}
	MemoryContextReset(asked_cx);
	asked = NIL;
	asked_set = NULL;
}

static void
clear_asked_rel(Oid relid)
{
	ListCell   *lc;

	if (asked == NIL)
		return;
	foreach(lc, asked)
	{
		SiftMaintReq *req = (SiftMaintReq *) lfirst(lc);

		if (req->rel == relid)
		{
			if (asked_set != NULL)
				(void) hash_search(asked_set, &(AskedKey) {req->rel, req->kind, req->part_id}, HASH_REMOVE, NULL);
			asked = foreach_delete_current(asked, lc);
		}
	}
}

static bool
maint_request_opts(Relation rel, SiftMaintKind kind, int tier, uint32 urgency, uint64 part_id, bool wake_backoff)
{
	static bool registered;
	SiftMaintReq req = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = kind,.tier = tier,.urgency = urgency,.part_id = part_id,.wake_backoff = wake_backoff};
	MemoryContext old;
	SiftMaintReq *queued;
	bool		found;

	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker() || !sift_maint_here_available())
		return false;
	sift_xact_touch();
	if (!registered)
	{
		sift_xact_callback(ask_queue, NULL);
		registered = true;
	}
	if (asked_cx == NULL)
		asked_cx = sift_cache_create_context("sift cache maintenance requests");
	if (asked_set == NULL)
		asked_set = hash_create("sift maintenance requests asked", 16, &(HASHCTL) {.keysize = sizeof(AskedKey),.entrysize = sizeof(AskedKey),.hcxt = asked_cx},
								HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	(void) hash_search(asked_set, &(AskedKey) {req.rel, kind, part_id}, HASH_ENTER, &found);
	if (found)
	{
		foreach_ptr(SiftMaintReq, prev, asked)
			if (prev->rel == req.rel && prev->kind == kind && prev->part_id == part_id)
			{
				sift_maint_req_merge(prev, &req);
				break;
			}
		return true;
	}
	old = MemoryContextSwitchTo(asked_cx);
	queued = memcpy(palloc(sizeof(req)), &req, sizeof(req));
	asked = lappend(asked, queued);
	MemoryContextSwitchTo(old);
	return true;
}

bool
sift_f2_maint_request_tier(Relation rel, SiftMaintKind kind, int tier, uint64 part_id)
{
	return maint_request_opts(rel, kind, tier, 0, part_id, false);
}

bool
sift_f2_maint_request(Relation rel, SiftMaintKind kind, uint64 part_id)
{
	return maint_request_opts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 0, part_id, false);
}

bool
sift_f2_maint_wake(Relation rel, SiftMaintKind kind, uint64 part_id)
{
	return maint_request_opts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 1000, part_id, true);
}

/* Whether the rewriting of the partition is due by what its entry says: level-0 parts to merge, dead rows at the share that is rewritten, or a column-delta chain to fold */
static bool
compaction_due(Relation rel, const SiftPartitionEntry *e)
{
	if (e->l0_count >= SIFT_COMPACT_L0_FANOUT)
		return true;
	if (e->total_rows > 0 && e->total_dead * 100 >= e->total_rows * (uint64) sift_dead_rewrite_pct)
		return true;
	return (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 && sift_manifest_read_col_delta(rel, e).npages >= SIFT_COL_DELTA_FOLD_PAGES;
}

static int
compact_tier_for(const SiftPartitionEntry *e)
{
	if (e->l0_count >= SIFT_COMPACT_L0_MAX)
		return SIFT_TIER_P0;
	return e->l0_count >= SIFT_COMPACT_L0_FANOUT ? SIFT_TIER_P1 : SIFT_TIER_P2;
}

/* The compaction of the partition at the tier of its level-0 parts: a breach (P0) wakes a slot that backed off */
static bool
request_compact(Relation rel, const SiftPartitionEntry *e)
{
	const int	tier = compact_tier_for(e);
	const bool	p0 = tier == SIFT_TIER_P0;

	return maint_request_opts(rel, SIFT_MK_COMPACT_PART, tier, p0 ? (uint32) e->l0_count : 0, e->part_id, p0);
}

void
sift_f2_maint_note_flushes(Relation rel, const SiftPartitionEntry *entries, int n)
{
	bool		waits = false;

	sift_f2_maint_note_parts(rel, entries, n, NULL, NULL);
	for (int i = 0; i < n; i++)
		if (entries[i].l0_count > SIFT_COMPACT_L0_FANOUT)
			(void) sift_f2_maint_wake(rel, SIFT_MK_COMPACT_PART, entries[i].part_id);
		else
			waits |= entries[i].l0_count > 0;
	if (waits && sift_f2_l0_crowded(rel))
		(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, 0);
}

void
sift_f2_maint_note_parts(Relation rel, const SiftPartitionEntry *entries, int n, bool (*wanted) (const SiftPartitionEntry *e, void *arg), void *arg)
{
	for (int i = 0; i < n; i++)
		if (compaction_due(rel, &entries[i]) && (wanted == NULL || wanted(&entries[i], arg)))
			(void) request_compact(rel, &entries[i]);
}

void
sift_f2_rescan_rel(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);

	if (meta.manifest_version <= 1 && meta.total_rows == 0 && meta.total_dead == 0)
		return;
	if (!(rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisvalid))
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_SLAB_FLUSH,.tier = SIFT_MAINT_TIER_DEFAULT});
	if (meta.total_rows > 0 || meta.total_dead > 0)
	{
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_PEND_DEL_FOLD,.tier = SIFT_MAINT_TIER_DEFAULT});
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_MAINT_TIER_DEFAULT});
	}
	if (rel->rd_rel->relkind == RELKIND_INDEX && sift_col_track_on(rel) && !(meta.state_flags & SIFT_META_FLAG_DELETES_HEARD))
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_TRACK_SEAL,.tier = SIFT_MAINT_TIER_DEFAULT});
}

/* Requests what the rewriting of the index needs; false when the queue is not there (nothing is left half asked: the caller does it) */
static bool
hand_off(Relation rel, const SiftF2Rel *f, const SiftManifestRead *mr, FullTransactionId horizon, SiftCompactCut cut)
{
	if (!sift_async_maintenance || !AmAutoVacuumWorkerProcess())
		return false;
	for (int i = 0; i < mr->n; i++)
	{
		const SiftPartitionEntry *e = &mr->entries[i];
		int			ngroups = planned_groups(rel, e, horizon, cut);

		if (e->l0_slab_blk != InvalidBlockNumber && !sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id))
			return false;
		if (ngroups > 0 && !request_compact(rel, e))
			return false;
	}
	return sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0) && (!sift_f2_scoped(rel) || sift_f2_scope_request_refresh(rel)) &&
		sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0);
}

/* Requests of two partitions coalesce into one of part_id 0, the whole relation (core/maint/sched.h) */
static bool
claimed(const SiftMaintClaim *claim, const SiftPartitionEntry *e)
{
	return claim->part_id == 0 || e->part_id == claim->part_id;
}

static bool
claimed_wanted(const SiftPartitionEntry *e, void *claim)
{
	return claimed(claim, e);
}

/* What a compaction that wrote leaves to do: the scope summaries when a refresh is due, the neighbours that are small now and the file that ended shorter */
static void
chain_after_compaction(Relation rel, int npartitions, bool scope_refreshed)
{
	if (npartitions > 1 || sift_proj_relation_has(rel))
		(void) sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0);
	if (sift_f2_scoped(rel) && !scope_refreshed)
		(void) sift_f2_scope_request_refresh(rel);
	(void) sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0);
}

/* The step that must come again (the budget or the pacer stopped it) before the one that waits for a quieter moment, before the one that is done */
static SiftMaintStep
later_of(SiftMaintStep a, SiftMaintStep b)
{
	if (a == SIFT_MSTEP_MORE || b == SIFT_MSTEP_MORE)
		return SIFT_MSTEP_MORE;
	if (a == SIFT_MSTEP_BUSY || b == SIFT_MSTEP_BUSY)
		return SIFT_MSTEP_BUSY;
	return a == SIFT_MSTEP_DEFERRED ? a : b;
}

/* The claimed partitions, compacted at the claim's tier; a claim of the whole relation (part_id 0) ends its step after the first partition that wrote or dropped parts, and seals only that one, so that one snapshot never holds the xmin horizon over all of them */
static SiftMaintStep
compact_part_step(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, const SiftManifestRead *mr, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 *written, bool *progress)
{
	const bool	scoped = sift_f2_scoped(rel);
	bool		refreshed = false;
	SiftMaintStep r = SIFT_MSTEP_DONE;
	uint64		sealed = claim->part_id;

	if (scoped)
		sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		for (int i = 0; i < mr->n && r != SIFT_MSTEP_MORE; i++)
			if (claimed(claim, &mr->entries[i]))
			{
				uint64		before = *written;
				bool		here = false;

				if (claim->tier < SIFT_TIER_P2 && compact_tier_for(&mr->entries[i]) >= SIFT_TIER_P2 &&
					!sift_f2_l0_crowded(rel) && sift_worker_paced() && sift_pacer_defer(SIFT_TIER_P2, RelationGetRelid(rel)))
				{
					r = later_of(r, SIFT_MSTEP_DEFERRED);
					continue;
				}
				r = later_of(r, compact_partition(rel, spec, &mr->entries[i], horizon, cut, cx, UINT64_MAX, written, claim, false, &here));
				*progress |= here;
				if (claim->part_id == 0 && (*written > before || here))
				{
					sealed = mr->entries[i].part_id;
					if (i + 1 < mr->n)
						r = SIFT_MSTEP_MORE;
				}
			}
		if (*written > 0 || *progress)
		{
			seal_parts(rel, horizon, sealed);
			if (scoped)
			{
				(void) sift_f2_scope_refresh(rel);
				refreshed = true;
			}
			chain_after_compaction(rel, mr->n, refreshed);
		}
	}
	PG_FINALLY();
	{
		if (scoped)
		{
			sift_f2s_bridge_clear_rel(rel);
			sift_horizon_vacuum_read_end(rel);
		}
	}
	PG_END_TRY();
	return r;
}

/* The job a step of the kind is noted as on the metapage (sift.worker_history) */
static SiftJob
job_of(SiftMaintKind kind)
{
	switch (kind)
	{
		case SIFT_MK_SLAB_FLUSH:
			return SIFT_JOB_PROMOTE;
		case SIFT_MK_SCOPE_REFRESH:
			return SIFT_JOB_ROLLUP;
		case SIFT_MK_TRACK_SEAL:
			return SIFT_JOB_TRACK;
		case SIFT_MK_PEND_DEL_FOLD:
		case SIFT_MK_TAIL_SHRINK:
			return SIFT_JOB_VACUUM;
		default:
			return SIFT_JOB_MERGE;
	}
}

/* One request of a worker for a sift_col index: the kinds it is asked, one partition or one pass of the relation for each */
SiftMaintStep
sift_f2_maint_step(Relation rel, const SiftMaintClaim *claim)
{
	bool		index = rel->rd_rel->relkind == RELKIND_INDEX;
	const SiftPartSpec *spec = index ? &sift_f2_rel(rel)->spec : &sift_f2_store_open(rel)->spec;
	FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
	SiftCompactCut cut = index ? sift_f2_rel_cut(sift_f2_rel(rel)) : sift_f2_store_cut(sift_f2_store_open(rel));
	int64		hot_cut = cut.at;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction");
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	SiftTailShrinkResult shrink;
	uint64		written = 0;
	SiftMaintStep r = SIFT_MSTEP_DONE;
	bool		progress = false;
	BufferAccessStrategy prev_ring = sift_maint_ring;
	TimestampTz start = GetCurrentTimestamp();

	sift_maint_ring_open();
	PG_TRY();
	{
		switch (claim->kind)
		{
			case SIFT_MK_SLAB_FLUSH:
				if (index && !rel->rd_index->indisvalid)
					break;
				for (int i = 0; i < mr.n; i++)
					if (claimed(claim, &mr.entries[i]) && mr.entries[i].l0_slab_blk != InvalidBlockNumber)
						(void) sift_l0_slab_flush(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec);
				break;
			case SIFT_MK_PEND_DEL_FOLD:
				for (int i = 0; i < mr.n; i++)
					if (claimed(claim, &mr.entries[i]) && mr.entries[i].pend_del_blk != InvalidBlockNumber)
						(void) sift_del_bulk(rel, mr.entries[i].part_id, mr.entries[i].key_lo, NULL, 0, true, spec);
				mr = sift_manifest_read_range(rel, NULL, NULL);
				sift_f2_maint_note_parts(rel, mr.entries, mr.n, claimed_wanted, (void *) claim);
				break;
			case SIFT_MK_COMPACT_PART:
				r = compact_part_step(rel, spec, claim, &mr, horizon, cut, cx, &written, &progress);
				break;
			case SIFT_MK_MERGE_PART:
				(void) sift_compact_merge_neighbours(rel);
				refresh_projections(rel);
				(void) sift_compact_pack_tails(rel);
				break;
			case SIFT_MK_SCOPE_REFRESH:
				if (sift_f2_scope_refresh(rel) > 0)
					(void) sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0);
				break;
			case SIFT_MK_TAIL_SHRINK:
				if (sift_worker_paced() && sift_pacer_defer(SIFT_TIER_P3, RelationGetRelid(rel)))
				{
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				if (sift_worker_paced() && sift_pacer_running_backends(MyDatabaseId) > 0)
				{
					r = SIFT_MSTEP_BUSY;
					break;
				}
				if (index || sift_f2_store_open(rel)->opts.vacuum_truncate)
				{
					shrink = shrink_tail(rel, horizon, hot_cut);
					if (shrink.lock_skipped && sift_worker_paced() && (!sift_standby_conflicts || !sift_maint_standby_streams()))
						sift_pacer_note_lock_yield(RelationGetRelid(rel));
					r = shrink.lock_skipped ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DONE;
				}
				break;
			case SIFT_MK_TRACK_SEAL:
				r = sift_f2_track_seal_step(rel, true, claim->enqueued_at);
				break;
			default:
				break;
		}
	}
	PG_FINALLY();
	{
		sift_maint_ring = prev_ring;
	}
	PG_END_TRY();
	MemoryContextDelete(cx);
	sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
	if ((r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE) && (!index || rel->rd_index->indisvalid))
		sift_col_meta_note_ok(rel, job_of(claim->kind), start, claim->kind == SIFT_MK_SLAB_FLUSH);
	return r;
}

/* The tail of the file a VACUUM in parallel mode owed to the end of its transaction: the relocation and the cuts it could not run (core/maint/vacuum.h) */
static void
owed_tail(Relation rel, const void *arg pg_attribute_unused(), int message_level pg_attribute_unused())
{
	(void) shrink_tail(rel, sift_standby_safe_horizon(rel, false), sift_f2_hot_cut(sift_f2_rel(rel)));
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
				budget = full ? UINT64_MAX : sift_vacuum_rewrite_budget(false);
	bool		within = false,
				here;
	int			scopes_refreshed = 0;
	volatile bool vac_read = false,
				vac_hold = false,
				vac_owed = false;
	BufferAccessStrategy prev_ring;
	TimestampTz start = GetCurrentTimestamp();
	uint64		wal_base = pgWalUsage.wal_bytes;

	if (stats == NULL)
		stats = palloc0(sizeof(IndexBulkDeleteResult));
	if (info->analyze_only)
		return stats;
	if (!sift_worker_paced())
		VacuumUpdateCosts();
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction");
	prev_ring = sift_maint_ring;
	sift_maint_ring_open();
	PG_TRY();
	{
		if (!AmAutoVacuumWorkerProcess() || full)
			vac_hold = sift_maint_rel_vacuum_begin(RelationGetRelid(rel));
		sift_f2_trace_begin(&tr, rel, SIFT_JOB_VACUUM, info->message_level == INFO);
		sift_errctx_push(&ctx, RelationGetRelid(rel));
		sift_horizon_vacuum_read_begin(rel);
		vac_read = true;
		sift_stage_flush(rel);
		sift_f2_journal_trim(rel);
		sift_f2_trace_phase(&tr, "settle");
		if (full)
			(void) sift_f2_settled_manifest(rel, &f->spec);
		else
			settle_due(rel, &f->spec, horizon);
		sift_horizon_vacuum_read_end(rel);
		vac_read = false;
		(void) sift_fsm_reclaim(rel);
		sift_horizon_vacuum_read_begin(rel);
		vac_read = true;
		mr = sift_manifest_read_range(rel, NULL, NULL);
		sift_f2_trace_phase(&tr, "seal");
		seal_parts(rel, horizon, 0);
		if (rel->rd_index->indisvalid && sift_col_track_on(rel))
			(void) sift_f2_track_seal_step(rel, false, 0);
		sift_f2_tier_maintain(rel, sift_f2_store_open(rel), horizon);
		here = full || !hand_off(rel, f, &mr, horizon, cut);
		if (here)
		{
			sift_f2_trace_phase(&tr, "compact");
			for (int i = 0; i < mr.n; i++)
				if (compact_foreground(rel, &f->spec, &mr.entries[i], horizon, cut, cx, budget, &written, mode == SIFT_F2_VACUUM_MERGE_ALL) == SIFT_MSTEP_MORE)
					break;
			sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
			within = written < budget;
			if (within)
				(void) sift_compact_merge_neighbours(rel);
			else
				sift_vacuum_say_deferred(info->message_level, written);
			if (sift_f2_scoped(rel))
			{
				sift_f2_trace_phase(&tr, "scope");
				scopes_refreshed = sift_f2_scope_refresh(rel);
				sift_f2s_bridge_clear_rel(rel);
			}
			if (within)
				(void) sift_compact_pack_tails(rel);
		}
		sift_horizon_vacuum_read_end(rel);
		vac_read = false;
		if (here && within)
			relocate_tail(rel, horizon, hot_cut, scopes_refreshed > 0);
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
			clear_asked_rel(RelationGetRelid(rel));
		pfree(mr.entries);
		if (rel->rd_index->indisvalid && (pgWalUsage.wal_bytes != wal_base || stats->tuples_removed > 0))
			sift_col_meta_note_ok(rel, SIFT_JOB_VACUUM, start, false);
		(void) sift_col_open_meta(rel, &meta);
		stats->num_pages = RelationGetNumberOfBlocks(rel);
		stats->num_index_tuples = meta.total_rows - meta.total_dead;
		sift_errctx_pop(&ctx);
		sift_f2_say_vacuum(&tr, info->message_level, stats->tuples_removed, shrink.lock_skipped);
		sift_f2_trace_end(&tr);
	}
	PG_FINALLY();
	{
		sift_f2s_bridge_clear_rel(rel);
		if (vac_read)
			sift_horizon_vacuum_read_end(rel);
		if (vac_hold && !vac_owed)
			sift_maint_rel_vacuum_end(RelationGetRelid(rel));
		sift_maint_ring = prev_ring;
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	return stats;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_compact_step);

/* (index, part_id, tier): one step of a worker's compaction of the partition (0: of every partition) at the tier of its request; done, more or deferred */
Datum
sift_test_f2_compact_step(PG_FUNCTION_ARGS)
{
	static const char *const names[] = {[SIFT_MSTEP_DONE] = "done", [SIFT_MSTEP_MORE] = "more", [SIFT_MSTEP_BUSY] = "busy", [SIFT_MSTEP_DEFERRED] = "deferred",
	[SIFT_MSTEP_FAILED] = "failed", [SIFT_MSTEP_GONE] = "gone"};
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
	SiftMaintClaim claim = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_COMPACT_PART,.tier = (SiftPacerTier) PG_GETARG_INT32(2),.part_id = (uint64) PG_GETARG_INT64(1)};
	SiftMaintStep step = sift_f2_maint_step(rel, &claim);

	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(names[step]));
}
#endif
