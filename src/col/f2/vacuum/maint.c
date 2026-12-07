/*
 * col/f2/vacuum/maint.c - maintenance queue requests and background worker steps for a sift_col index or Format 2.0 sift_table (spec 49 7.1).
 */
#include "postgres.h"

#include "access/xact.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/hsearch.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/stats.h"
#include "col/f2/cache.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/f2.h"
#include "col/f2/del/slab.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/run.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "table/f2/col_delta/col_delta.h"

bool
sift_f2_l0_crowded(Relation rel)
{
	SiftManifestRead mr = sift_plan_cache_directory(rel);
	const bool	crowded = sift_compact_l0_crowded(mr.entries, mr.n);

	pfree(mr.entries);
	return crowded;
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

void
sift_f2_vac_clear_asked_rel(Oid relid)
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
	const bool	keep_dead = sift_f2_store_open(rel)->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex;

	if (e->l0_count >= SIFT_COMPACT_L0_FANOUT)
		return true;
	if (!keep_dead && e->total_rows > 0 && e->total_dead * 100 >= e->total_rows * (uint64) sift_dead_rewrite_pct)
		return true;
	return (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 && sift_manifest_read_col_delta(rel, e).npages >= SIFT_COL_DELTA_FOLD_PAGES;
}

int
sift_f2_vac_compact_tier(const SiftPartitionEntry *e)
{
	if (e->l0_count >= SIFT_COMPACT_L0_MAX)
		return SIFT_TIER_P0;
	return e->l0_count >= SIFT_COMPACT_L0_FANOUT ? SIFT_TIER_P1 : SIFT_TIER_P2;
}

/* The compaction of the partition at the tier of its level-0 parts: a breach (P0) wakes a slot that backed off */
bool
sift_f2_vac_request_compact(Relation rel, const SiftPartitionEntry *e)
{
	const int	tier = sift_f2_vac_compact_tier(e);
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
			(void) sift_f2_vac_request_compact(rel, &entries[i]);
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
chain_after_compaction(Relation rel, int npartitions, bool scope_refreshed, bool backpressure)
{
	BlockNumber hw;
	BlockNumber nblocks;
	uint64		reclaimable;

	if ((npartitions > 1 || sift_proj_relation_has(rel)) && !backpressure)
		(void) sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0);
	if (sift_f2_scoped(rel) && !scope_refreshed)
		(void) sift_f2_scope_request_refresh(rel);
	hw = sift_col_meta_read(rel).high_water;
	nblocks = RelationGetNumberOfBlocks(rel);
	reclaimable = sift_fsm_reusable_blocks(rel) + (nblocks > hw ? nblocks - hw : 0);
	if (!backpressure && hw > 0 && reclaimable >= SIFT_TAIL_SHRINK_MIN_BLOCKS && reclaimable * 100 >= (uint64) hw * 15)
		(void) maint_request_opts(rel, SIFT_MK_TAIL_SHRINK, SIFT_TIER_P1, 5000, 0, true);
	else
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

static SiftManifestRead
maint_read_all(Relation rel)
{
	return sift_manifest_read_range(rel, NULL, NULL);
}

/* The claimed partitions, compacted at the claim's tier; a claim of the whole relation (part_id 0) ends its step after the first partition that wrote or dropped parts, and seals only that one, so that one snapshot never holds the xmin horizon over all of them */
static SiftMaintStep
compact_part_step(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 *written, bool *progress, bool backpressure, bool keep_dead)
{
	const bool	scoped = sift_f2_scoped(rel);
	bool		refreshed = false;
	SiftMaintStep r = SIFT_MSTEP_DONE;
	uint64		sealed = claim->part_id;
	volatile int nparts = 0;

	if (backpressure && claim->tier >= SIFT_TIER_P2)
		return SIFT_MSTEP_DEFERRED;
	(void) sift_fsm_reclaim(rel);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = maint_read_all(rel);

		nparts = mr.n;
		for (int i = 0; i < mr.n && r != SIFT_MSTEP_MORE; i++)
			if (claimed(claim, &mr.entries[i]))
			{
				uint64		before = *written;
				bool		here = false;

				if (claim->tier < SIFT_TIER_P2 && sift_f2_vac_compact_tier(&mr.entries[i]) >= SIFT_TIER_P2 &&
					!sift_f2_l0_crowded(rel) && sift_worker_paced() && sift_pacer_defer(SIFT_TIER_P2, RelationGetRelid(rel)))
				{
					r = later_of(r, SIFT_MSTEP_DEFERRED);
					continue;
				}
				r = later_of(r, sift_f2_vac_compact_partition(rel, spec, &mr.entries[i], horizon, cut, cx, UINT64_MAX, written, claim, false, backpressure, keep_dead, &here));
				*progress |= here;
				if (claim->part_id == 0 && (*written > before || here))
				{
					sealed = mr.entries[i].part_id;
					if (i + 1 < mr.n)
						r = SIFT_MSTEP_MORE;
				}
			}
		pfree(mr.entries);
		if (*written > 0 || *progress)
		{
			sift_f2_vac_seal_parts(rel, horizon, sealed);
			if (scoped && r != SIFT_MSTEP_MORE && !backpressure &&
				!sift_maint_rel_has_other(sift_maint_table(), MyDatabaseId, RelationGetRelid(rel), SIFT_MK_COMPACT_PART, claim->part_id) &&
				sift_f2_scope_retired_named(rel))
			{
				(void) sift_f2_scope_refresh(rel);
				refreshed = true;
			}
		}
	}
	PG_FINALLY();
	{
		if (scoped)
			sift_f2s_bridge_clear_rel(rel);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (*written > 0 || *progress)
	{
		(void) sift_fsm_reclaim(rel);
		chain_after_compaction(rel, nparts, refreshed, backpressure);
	}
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
static void
note_pend_del_parts(Relation rel, const SiftMaintClaim *claim)
{
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = maint_read_all(rel);

		sift_f2_maint_note_parts(rel, mr.entries, mr.n, claimed_wanted, (void *) claim);
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
}

SiftMaintStep
sift_f2_maint_step(Relation rel, const SiftMaintClaim *claim)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	bool		index = store->host->host_kind == SIFT_F2_HOST_INDEX;
	bool		keep_dead = !index && rel->rd_rel->relhasindex;
	const SiftPartSpec *spec = &store->spec;
	FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
	SiftCompactCut cut = sift_f2_store_cut(store);
	int64		hot_cut = cut.at;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction");
	SiftManifestRead mr;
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
				mr = maint_read_all(rel);
				for (int i = 0; i < mr.n; i++)
					if (claimed(claim, &mr.entries[i]) && mr.entries[i].l0_slab_blk != InvalidBlockNumber)
					{
						(void) sift_l0_slab_flush(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec);
						sift_vacuum_delay_point();
						sift_f2_pace_pay();
					}
				pfree(mr.entries);
				break;
			case SIFT_MK_PEND_DEL_FOLD:
				mr = maint_read_all(rel);
				for (int i = 0; i < mr.n; i++)
					if (claimed(claim, &mr.entries[i]) && mr.entries[i].pend_del_blk != InvalidBlockNumber)
					{
						(void) sift_del_bulk(rel, mr.entries[i].part_id, mr.entries[i].key_lo, NULL, 0, true, spec);
						sift_vacuum_delay_point();
						sift_f2_pace_pay();
					}
				pfree(mr.entries);
				note_pend_del_parts(rel, claim);
				break;
			case SIFT_MK_COMPACT_PART:
				r = compact_part_step(rel, spec, claim, horizon, cut, cx, &written, &progress, sift_fsm_quarantine_backpressure(rel), keep_dead);
				break;
			case SIFT_MK_MERGE_PART:
				if (sift_fsm_quarantine_backpressure(rel))
				{
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				(void) sift_compact_merge_neighbours(rel);
				sift_f2_pace_pay();
				sift_f2_vac_refresh_projections(rel);
				sift_f2_pace_pay();
				(void) sift_compact_pack_tails(rel);
				break;
			case SIFT_MK_SCOPE_REFRESH:
				if (sift_fsm_quarantine_backpressure(rel))
				{
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				if (sift_f2_scope_refresh(rel) > 0)
					(void) sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0);
				break;
			case SIFT_MK_TAIL_SHRINK:
				if (sift_worker_paced() && sift_pacer_defer(claim->tier, RelationGetRelid(rel)))
				{
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				if (index || sift_f2_store_open(rel)->opts.vacuum_truncate)
				{
					shrink = sift_f2_vac_shrink_tail(rel, horizon, hot_cut);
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
