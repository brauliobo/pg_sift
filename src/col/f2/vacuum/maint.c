/*
 * col/f2/vacuum/maint.c - maintenance queue requests and background worker steps for a sift_col index or Format 2.0 sift_table (spec 49 7.1).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "core/maint/options.h"
#include "core/derived.h"

#include "access/relation.h"
#include "access/xact.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/array.h"
#include "utils/hsearch.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/stats.h"
#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/del/slab.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/test_int.h"
#include "col/f2/tail_int.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/run.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f2/manifest/test.h"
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

SiftCompactPolicy
sift_f2_compact_policy(Relation rel)
{
	SiftCompactPolicy policy;
	int			pct = sift_dead_rewrite_pct;

	if (rel->rd_rel->relkind == RELKIND_INDEX)
	{
		const SiftColOptions *o = sift_col_options(rel);

		policy = (SiftCompactPolicy) {o->compact_l0_threshold, o->dead_scale_factor};
	}
	else
	{
		const SiftF2StoreOpts *o = &sift_f2_store_open(rel)->opts;

		policy = (SiftCompactPolicy) {o->compact_l0_threshold, o->dead_scale_factor};
		if (o->dead_rewrite_pct > 0)
			pct = o->dead_rewrite_pct;
	}
	if (policy.dead_scale < 0)
		policy.dead_scale = pct / 100.0;
	return policy;
}

static uint32
l0_threshold(Relation rel)
{
	int threshold = sift_f2_compact_policy(rel).l0_threshold;

	return threshold > 0 ? threshold : SIFT_COMPACT_L0_FANOUT;
}

bool
sift_f2_l0_crowded(Relation rel)
{
	uint32		n;
	uint64		l0 = sift_plan_cache_l0_count(rel, &n);

	return sift_compact_l0_crowded_count(l0, n);
}

/* PREPARE publishes its requests with the transaction ID so a worker can wait for the outcome across sessions. */
static List *asked;
static HTAB *asked_set;
static MemoryContext asked_cx;

typedef struct AskedKey
{
	Oid			rel;
	int32		kind;
	uint64		part_id;
} AskedKey;

static AskedKey
asked_key(const SiftMaintReq *req)
{
	return (AskedKey) {req->rel, req->kind, req->part_id};
}

static void
ask_queue(XactEvent event, void *arg pg_attribute_unused())
{
	if (asked == NIL || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE))
		return;
	if (event != XACT_EVENT_ABORT)
		foreach_ptr(SiftMaintReq, req, asked)
		{
			SiftMaintEnq res;

			if (req->kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
				continue;
			if (event == XACT_EVENT_PREPARE)
				req->prepared_xid = GetTopTransactionIdIfAny();
			res = sift_maint_enqueue_here(req);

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

		if (req->rel == relid && req->kind != SIFT_MK_SCOPE_REFRESH)
		{
			AskedKey	key = asked_key(req);

			if (asked_set != NULL)
				(void) hash_search(asked_set, &key, HASH_REMOVE, NULL);
			asked = foreach_delete_current(asked, lc);
		}
	}
}

static bool
maint_request_opts(Relation rel, SiftMaintReq req)
{
	static bool registered;
	SiftMaintKind kind = req.kind;
	AskedKey	key = asked_key(&req);
	MemoryContext old;
	SiftMaintReq *queued;
	bool		found;

	if (!sift_maint_options(rel)->enabled)
		return true;
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker() || !sift_maint_here_available())
		return false;
	if (kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
		return true;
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
	(void) hash_search(asked_set, &key, HASH_ENTER, &found);
	if (found)
	{
		foreach_ptr(SiftMaintReq, prev, asked)
			if (prev->rel == req.rel && prev->kind == kind && asked_key(prev).part_id == key.part_id)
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

static bool
maint_request_parts(Relation rel, SiftMaintKind kind, int tier, uint32 urgency, uint64 part_id, const uint8 *key_lo, bool wake_backoff)
{
	SiftMaintReq req = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = kind,.tier = tier,.urgency = urgency,.part_id = part_id,.wake_backoff = wake_backoff};

	Assert((part_id == 0) == (key_lo == NULL));
	if (part_id != 0)
		memcpy(req.part_key.lo, key_lo, sizeof(req.part_key.lo));
	return maint_request_opts(rel, req);
}

void
sift_f2_queue_refresh(Relation index, SiftRefreshPolicy policy)
{
	(void) maint_request_opts(index, (SiftMaintReq) {.db = MyDatabaseId, .rel = RelationGetRelid(index),
						.kind = SIFT_MK_DERIVED_REFRESH, .tier = SIFT_MAINT_TIER_DEFAULT, .part_key.refresh = policy});
}

bool
sift_f2_maint_request_tier(Relation rel, SiftMaintKind kind, int tier, uint64 part_id, const uint8 *key_lo)
{
	return maint_request_parts(rel, kind, tier, 0, part_id, key_lo, false);
}

static uint64
tail_reclaimable_blocks(Relation rel, BlockNumber hw, BlockNumber nblocks)
{
	uint64		room = sift_fsm_reusable_blocks(rel);
	uint64		upper = room + sift_fsm_stats_fast(rel).quarantine_blocks + (nblocks > hw ? nblocks - hw : 0);

	if (upper < SIFT_TAIL_SHRINK_MIN_BLOCKS || upper * 20 < nblocks)
		return 0;
	uint64		suffix = sift_fsm_suffix_blocks(rel, nblocks);

	if (suffix >= SIFT_TAIL_SHRINK_MIN_BLOCKS || room < SIFT_TAIL_SHRINK_MIN_BLOCKS)
		return suffix;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift tail preview");
	MemoryContext old = MemoryContextSwitchTo(cx);

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		uint8		key[SIFT_BOUND_BYTES] = {0};
		Tail		t = sift_tail_collect(rel, &meta, sift_tail_slab_run_start(rel, hw), key, NULL);
		SiftTailPick pick;
		BlockNumber cut;

		if (sift_tail_pick_cut(t.span, t.part, t.n, hw, t.slab_lo == hw || t.slab_pins, Min(room, SIFT_TAIL_MOVE_BLOCKS),
							   SIFT_TAIL_SHRINK_MIN_BLOCKS, hw - Min(room, hw), &cut))
			suffix = hw - cut;
		else if (sift_tail_pick(t.span, t.n, hw, room, SIFT_TAIL_SHRINK_MIN_BLOCKS, &pick))
			suffix = Min(room, hw - pick.below_cut);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	return suffix;
}

bool
sift_f2_maint_request(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)
{
	return maint_request_parts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 0, part_id, key_lo, false);
}

bool
sift_f2_maint_wake(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)
{
	return maint_request_parts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 1000, part_id, key_lo, true);
}

/* A sift_table with indexes keeps its dead rows for their VACUUM: only an index drops them when it compacts */
static bool
keeps_dead(Relation rel)
{
	return sift_f2_store_open(rel)->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex;
}

static bool
single_dead_l0(Relation rel, const SiftPartitionEntry *e)
{
	bool		due = false;

	if (e->l0_count != 1 || e->total_dead == 0)
		return false;
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftPartitionEntry fresh;

		if (sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh) && fresh.l0_count == 1)
		{
			int			nparts;
			SiftPartDesc *parts = sift_manifest_read_parts(rel, &fresh, &nparts);

			for (int i = 0; i < nparts && !due; i++)
				due = sift_compact_dead_l0(&parts[i], sift_f2_compact_policy(rel).dead_scale);
			pfree(parts);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return due;
}

uint32
sift_f2_fold_pages(Relation rel, const SiftPartitionEntry *e)
{
	SiftColDeltaAnchor anchor;

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return 0;
	anchor = sift_manifest_read_col_delta(rel, e);
	return sift_f2_fold_due(rel, anchor, e->total_bytes) ? anchor.npages : 0;
}

bool
sift_f2_vac_has_high_cd(Relation rel, const SiftPartitionEntry *e)
{
	return sift_f2_fold_pages(rel, e) >= SIFT_COL_DELTA_HIGH_FOLD_PAGES;
}

static bool
partition_dead_due(Relation rel, const SiftPartitionEntry *e)
{
	return sift_compact_dead_due(e->total_dead, e->total_rows, sift_f2_compact_policy(rel).dead_scale);
}

bool
sift_f2_vac_request_compact(Relation rel, const SiftPartitionEntry *e, bool planned)
{
	const bool	keep_dead = keeps_dead(rel);
	uint32		cdpages = sift_f2_fold_pages(rel, e);

	if (e->l0_count >= SIFT_COMPACT_L0_MAX)
		return maint_request_parts(rel, SIFT_MK_COMPACT_PART, SIFT_TIER_P0, e->l0_count, e->part_id, e->key_lo, true);
	if (e->l0_count >= l0_threshold(rel) || (!keep_dead && single_dead_l0(rel, e)) ||
		cdpages >= SIFT_COL_DELTA_FOLD_MAX_PAGES)
		return maint_request_parts(rel, SIFT_MK_COMPACT_PART, SIFT_TIER_P1, 0, e->part_id, e->key_lo, false);
	if (planned || (!keep_dead && partition_dead_due(rel, e)) || cdpages > 0)
		return maint_request_parts(rel, SIFT_MK_COMPACT_L2, SIFT_TIER_P2, 0, e->part_id, e->key_lo, false);
	return true;
}

/*
 * Whether a flush queues a job for the partition, and *kind: compact_l1 when the plan it runs has groups, else compact_l2 when the compact_l1 plan leaves it groups above level 0.
 * Never an empty job, and none missed.
 */
static bool
partition_compact_due(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, FullTransactionId horizon, SiftCompactCut cut, bool keep_dead, SiftMaintKind *kind)
{
	bool		due = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftPartitionEntry fresh;
		int			l2_groups = 0;

		if (sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh) &&
			sift_f2_vac_planned_groups(rel, &store->spec, &fresh, horizon, cut, keep_dead, SIFT_COMPACT_LIGHT, 0, NULL, &l2_groups) > 0)
			due = true, *kind = SIFT_MK_COMPACT_PART;
		else if (l2_groups > 0)
			due = true, *kind = SIFT_MK_COMPACT_L2;
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return due;
}

void
sift_f2_maint_note_flushes(Relation rel, const SiftPartitionEntry *entries, int n)
{
	bool		waits = false;
	FullTransactionId horizon = InvalidFullTransactionId;

	if (!sift_maint_here_available())
		return;
	const SiftF2Store *store = sift_f2_store_open(rel);
	const SiftCompactCut cut = sift_f2_store_cut(store);
	const bool	keep_dead = keeps_dead(rel);

	sift_f2_maint_note_parts(rel, entries, n);
	for (int i = 0; i < n; i++)
	{
		bool		urgent = entries[i].l0_count > l0_threshold(rel);
		SiftMaintKind kind;

		waits |= !urgent && entries[i].l0_count > 0;
		if (!sift_compact_light_maybe(&entries[i], &cut, keep_dead))
			continue;
		if (!FullTransactionIdIsValid(horizon))
			horizon = sift_standby_safe_horizon(rel, false);
		if (!partition_compact_due(rel, store, &entries[i], horizon, cut, keep_dead, &kind))
			continue;
		if (urgent && kind == SIFT_MK_COMPACT_PART)
			(void) sift_f2_maint_wake(rel, kind, entries[i].part_id, entries[i].key_lo);
		else
			(void) sift_f2_maint_request(rel, kind, entries[i].part_id, entries[i].key_lo);
	}
	if (waits && sift_f2_l0_crowded(rel))
		(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, 0, NULL);
}

void
sift_f2_maint_note_parts(Relation rel, const SiftPartitionEntry *entries, int n)
{
	for (int i = 0; i < n; i++)
		(void) sift_f2_vac_request_compact(rel, &entries[i], false);
}

#ifdef SIFT_TESTING
static uint64 claim_route_visits = PG_UINT64_MAX;
#endif

static SiftManifestRead
maint_read_all(Relation rel)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

#ifdef SIFT_TESTING
	if (claim_route_visits == 0)
		claim_route_visits = Max(mr.pages, 1);
#endif
	return mr;
}

static SiftManifestRead
maint_read_claim(Relation rel, const SiftMaintClaim *claim)
{
	if (claim->part_id == 0)
		return maint_read_all(rel);

	SiftPartitionEntry *entry = palloc(sizeof(*entry));
#ifdef SIFT_TESTING
	uint64		visits = sift_test_manifest_dir_visits;
#endif
	bool		found = sift_manifest_find_entry(rel, claim->part_id, claim->part_key.lo, entry);

#ifdef SIFT_TESTING
	if (claim_route_visits == 0)
		claim_route_visits = Max(sift_test_manifest_dir_visits - visits, 1);
#endif
	return (SiftManifestRead) {.entries = entry,.n = found};
}

void
sift_f2_rescan_rel(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	bool		index = rel->rd_rel->relkind == RELKIND_INDEX;

	if ((index && !rel->rd_index->indisvalid) ||
		(meta.manifest_version <= 1 && meta.total_rows == 0 && meta.total_dead == 0))
		return;
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = maint_read_all(rel);
		FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
		for (int i = 0; i < mr.n; i++)
		{
			const SiftPartitionEntry *e = &mr.entries[i];

			if (sift_l0_slab_due(rel, e, horizon) != InvalidBlockNumber)
				(void) sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id, e->key_lo);
			if (sift_pend_del_chain_ready(rel, e, SIFT_PEND_DEL_FOLD_PAGES, 0, true))
				(void) sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, e->part_id, e->key_lo);
			(void) sift_f2_vac_request_compact(rel, e, false);
		}
		(void) sift_f2_maint_queue_rewrites(rel, &mr, sift_fsm_quarantine_backpressure(rel));
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (index && sift_col_track_on(rel) && !(meta.state_flags & SIFT_META_FLAG_DELETES_HEARD))
		(void) sift_f2_maint_request(rel, SIFT_MK_TRACK_SEAL, 0, NULL);
}

static int
tail_tier(Relation rel)
{
	if (sift_maint_standby_blocks_tail())
		return -1;
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	BlockNumber hw = sift_col_meta_read(rel).high_water;
	uint64		suffix = tail_reclaimable_blocks(rel, hw, nblocks);

	if (suffix < SIFT_TAIL_SHRINK_MIN_BLOCKS || suffix * 20 < nblocks)
		return -1;
	return !sift_maint_standby_streams() && suffix * 4 >= hw ? SIFT_TIER_P1 : SIFT_TIER_P3;
}

bool
sift_f2_request_tail_if_due(Relation rel)
{
	int			tier = tail_tier(rel);
	bool		urgent = tier == SIFT_TIER_P1;

	return tier < 0 || maint_request_parts(rel, SIFT_MK_TAIL_SHRINK, tier, urgent ? 5000 : 0, 0, NULL, urgent);
}

bool
sift_f2_maint_queue_rewrites(Relation rel, const SiftManifestRead *mr, bool backpressure)
{
	bool		ok = true;

	if (!backpressure && sift_compact_neighbours_due(mr))
		ok = sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0, NULL);
	if (sift_f2_scoped(rel))
		ok &= sift_f2_scope_request_refresh(rel);
	if (!backpressure)
		ok &= sift_f2_request_tail_if_due(rel);
	return ok;
}

static void
chain_after_compaction(Relation rel, bool merge_due, bool backpressure)
{
	if (merge_due)
		(void) sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0, NULL);
	else if (!backpressure)
		sift_derived_request_for_base(rel);
	if (sift_f2_scoped(rel))
		(void) sift_f2_scope_request_refresh(rel);
	if (!backpressure)
		(void) sift_f2_request_tail_if_due(rel);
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

static SiftMaintStep
compact_walk(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, FullTransactionId horizon, SiftCompactCut cut,
			 MemoryContext cx, MemoryContext plan, uint64 *written, bool *progress, bool backpressure, bool keep_dead, SiftPartitionEntry *target, SiftMaintCursor *cursor)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_walk_visits, count));
	const bool	whole = claim->part_id == 0;
	MemoryContext caller = CurrentMemoryContext;

	for (;;)
	{
		SiftManifestRead mr = whole ? sift_manifest_read_leaf_from(rel, cursor->key_lo) : maint_read_claim(rel, claim);

		for (int i = 0; i < mr.n; i++)
		{
			SiftPartitionEntry fresh;
			const SiftPartitionEntry *e = &mr.entries[i];
			uint64		before = *written;
			bool		here = false;
			uint8		compact;
			SiftMaintStep step;

			if (whole)
			{
				if (!sift_manifest_find_entry(rel, e->part_id, e->key_lo, &fresh))
					continue;
				e = &fresh;
			}
			if (e->nparts == 0)
				continue;
			MemoryContextSwitchTo(plan);
			sift_maint_stage(SIFT_PHASE_SCAN, i, mr.n);
			compact = cursor->compact_part == e->part_id ? cursor->compact : 0;
			{
				uint32		cdpages = sift_f2_fold_pages(rel, e);
				bool		pressed;

				if (rel->rd_rel->relkind != RELKIND_INDEX)
				{
					if (cdpages > 0)
						compact |= SIFT_COMPACT_FOLD_DELTA;
					if (!keep_dead && partition_dead_due(rel, e))
						compact |= SIFT_COMPACT_REWRITE_DEAD;
				}
				pressed = backpressure && claim->tier >= SIFT_TIER_P2 && cdpages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;

				if ((claim->kind == SIFT_MK_COMPACT_PART && cdpages >= SIFT_COL_DELTA_HIGH_FOLD_PAGES) || pressed)
				{
					uint64		cd_written = 0;

					step = sift_f2_vac_fold_high_cd(rel, spec, e, horizon, cut, cx, &cd_written, keep_dead, &here);
					if (cd_written > 0 || here)
					{
						step = SIFT_MSTEP_MORE;
						here = true;
					}
				}
				else if (claim->tier < SIFT_TIER_P2 && sift_worker_paced() && e->l0_count < l0_threshold(rel) &&
						 !(!keep_dead && single_dead_l0(rel, e)) && !sift_f2_l0_crowded(rel) && sift_pacer_defer(SIFT_TIER_P2, RelationGetRelid(rel)))
				{
					sift_maint_skip(SIFT_SKIP_PACER_OLTP);
					step = SIFT_MSTEP_DEFERRED;
				}
				else
					step = sift_f2_vac_compact_partition(rel, spec, e, horizon, cut, cx, sift_f2_step_budget(),
														 written, claim, false, backpressure, keep_dead, compact, &here);
			}
			MemoryContextSwitchTo(caller);
			MemoryContextReset(plan);
			*progress |= here;
			if (*written > before || here)
				*target = *e;
			if (whole && compact != 0 && (step == SIFT_MSTEP_DEFERRED || step == SIFT_MSTEP_BUSY))
			{
				if (sift_f2_maint_request_tier(rel, claim->kind, claim->tier, e->part_id, e->key_lo))
					step = SIFT_MSTEP_DONE;
				compact = 0;
			}
			if (step != SIFT_MSTEP_DONE && compact != 0)
			{
				cursor->compact = compact;
				cursor->compact_part = e->part_id;
				memcpy(cursor->key_lo, e->key_lo, sizeof(cursor->key_lo));
				cursor->active = whole;
				pfree(mr.entries);
				return step;
			}
			cursor->compact = 0;
			cursor->compact_part = 0;
			if (cursor->rewind)
			{
				*cursor = (SiftMaintCursor) {0};
				pfree(mr.entries);
				return SIFT_MSTEP_MORE;
			}
			if (step != SIFT_MSTEP_MORE)
				cursor->retry = later_of(cursor->retry, step);
			if (step == SIFT_MSTEP_MORE || (whole && target->part_id != 0 && e->key_hi[0] != 0))
			{
				if (whole)
				{
					memcpy(cursor->key_lo, step == SIFT_MSTEP_MORE ? e->key_lo : e->key_hi, sizeof(cursor->key_lo));
					cursor->active = true;
				}
				pfree(mr.entries);
				return SIFT_MSTEP_MORE;
			}
		}
		if (whole)
			memcpy(cursor->key_lo, mr.entries[mr.n - 1].key_hi, sizeof(cursor->key_lo));
		pfree(mr.entries);
		if (!whole || cursor->key_lo[0] == 0)
			break;
	}
	if (cursor->rewind)
	{
		*cursor = (SiftMaintCursor) {0};
		return SIFT_MSTEP_MORE;
	}
	cursor->compact = 0;
	return cursor->retry;
}

/* A chain long enough to fold on its own still folds under a pinned quarantine. A shorter one waits. */
static bool
backpressure_fold_due(Relation rel, const SiftMaintClaim *claim)
{
	volatile bool due = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = maint_read_claim(rel, claim);

		for (int i = 0; i < mr.n && !due; i++)
			due = sift_f2_fold_pages(rel, &mr.entries[i]) >= SIFT_COL_DELTA_FOLD_MAX_PAGES;
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return due;
}

static SiftMaintStep
compact_part_step(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, FullTransactionId horizon, SiftCompactCut cut, MemoryContext cx, uint64 *written, bool *progress, bool backpressure, bool keep_dead)
{
	bool		merge_due = false;
	SiftMaintStep r;
	SiftPartitionEntry target = {0};
	SiftMaintCursor cursor = claim->cursor;
	MemoryContext plan;

	if (backpressure && claim->tier >= SIFT_TIER_P2 && !backpressure_fold_due(rel, claim))
	{
		sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
		return SIFT_MSTEP_DEFERRED;
	}
	/* Reclaim and the rest of the step log a page even when the rewrite does not run. */
	if (sift_maint_step_active() && sift_maint_step_bytes() + sift_maint_page_write_cost(rel, 1) > sift_f2_step_budget())
		return SIFT_MSTEP_DEFERRED;
	(void) sift_fsm_reclaim(rel);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		plan = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction plan");
		r = compact_walk(rel, spec, claim, horizon, cut, cx, plan, written, progress, backpressure, keep_dead, &target, &cursor);
		MemoryContextDelete(plan);
		if (target.part_id != 0)
		{
			SiftPartitionEntry fresh;

			sift_f2_vac_seal_parts(rel, horizon, &target);
			if (!backpressure && sift_manifest_find_entry(rel, target.part_id, target.key_lo, &fresh))
				merge_due = sift_compact_merge_due(rel, &fresh);
			sift_f2s_bridge_prune(rel);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (target.part_id != 0)
	{
		(void) sift_fsm_reclaim(rel);
		chain_after_compaction(rel, merge_due, backpressure);
	}
	if (cursor.active || cursor.compact != 0 || claim->cursor.active || claim->cursor.compact != 0)
		sift_maint_set_cursor(claim, r == SIFT_MSTEP_MORE || cursor.compact != 0 ? &cursor : &(SiftMaintCursor) {0});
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
		case SIFT_MK_TRACK_PROBE:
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
		SiftManifestRead mr = maint_read_claim(rel, claim);

		sift_f2_maint_note_parts(rel, mr.entries, mr.n);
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
	bool		keep_dead = keeps_dead(rel);
	const SiftPartSpec *spec = &store->spec;
	FullTransactionId horizon = sift_standby_safe_horizon(rel, false);
	SiftCompactCut cut = sift_f2_store_cut(store);
	int64		hot_cut = cut.at;
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx = sift_mem_allocset_create(caller, "sift compaction");
	SiftManifestRead mr;
	SiftTailShrinkResult shrink = {0};
	uint64		written = 0;
	uint64		budget = sift_f2_step_budget();
	const uint64 started = sift_maint_step_bytes();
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
				mr = maint_read_claim(rel, claim);
				for (int i = 0; i < mr.n; i++)
				{
					BlockNumber head = sift_l0_slab_due(rel, &mr.entries[i], horizon);

					if (head == InvalidBlockNumber)
						continue;
					sift_maint_stage(SIFT_PHASE_SCAN, i, mr.n);
					if (sift_maint_step_spent(budget))
					{
						r = SIFT_MSTEP_MORE;
						break;
					}
					if (sift_l0_slab_flush_at(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec, head))
						progress = true;
					else
						r = SIFT_MSTEP_MORE;
					sift_vacuum_delay_point();
					sift_f2_pace_pay();
				}
				if (sift_maint_step_spent(budget))
					r = SIFT_MSTEP_MORE;
				else if (r == SIFT_MSTEP_MORE && !progress)
					r = SIFT_MSTEP_BUSY;
				pfree(mr.entries);
				break;
			case SIFT_MK_PEND_DEL_FOLD:
				mr = maint_read_claim(rel, claim);
				for (int i = 0; i < mr.n; i++)
					if (sift_pend_del_chain_ready(rel, &mr.entries[i], SIFT_PEND_DEL_FOLD_PAGES, 0, true))
					{
						sift_maint_stage(SIFT_PHASE_SCAN, i, mr.n);
						if (sift_maint_step_spent(budget))
						{
							r = SIFT_MSTEP_MORE;
							break;
						}
						(void) sift_del_bulk(rel, mr.entries[i].part_id, mr.entries[i].key_lo, NULL, 0, true, spec);
						sift_vacuum_delay_point();
						sift_f2_pace_pay();
					}
				if (sift_maint_step_spent(budget))
					r = SIFT_MSTEP_MORE;
				pfree(mr.entries);
				(void) sift_fsm_reclaim(rel);
				note_pend_del_parts(rel, claim);
				break;
			case SIFT_MK_COMPACT_PART:
			case SIFT_MK_COMPACT_L2:
				r = compact_part_step(rel, spec, claim, horizon, cut, cx, &written, &progress, sift_fsm_quarantine_backpressure(rel), keep_dead);
				break;
			case SIFT_MK_MERGE_PART:
				if (sift_fsm_quarantine_backpressure(rel))
				{
					sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				(void) sift_compact_merge_neighbours(rel);
				sift_f2_pace_pay();
				if (!sift_maint_step_spent(budget))
					sift_derived_request_for_base(rel);
				sift_f2_pace_pay();
				if (!sift_maint_step_spent(budget))
					(void) sift_compact_pack_tails(rel);
				if (sift_maint_step_spent(budget))
					r = SIFT_MSTEP_MORE;
				break;
			case SIFT_MK_SCOPE_REFRESH:
				if (sift_fsm_quarantine_backpressure(rel))
				{
					sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				if (sift_f2_scope_refresh(rel) > 0)
					(void) sift_f2_request_tail_if_due(rel);
				if (sift_maint_step_spent(budget))
					r = SIFT_MSTEP_MORE;
				break;
			case SIFT_MK_TAIL_SHRINK:
				if (sift_maint_standby_blocks_tail())
				{
					shrink.standby_skipped = true;
					break;
				}
				if (sift_worker_paced() && sift_pacer_defer(claim->tier, RelationGetRelid(rel)))
				{
					sift_maint_skip(SIFT_SKIP_PACER_OLTP);
					r = SIFT_MSTEP_DEFERRED;
					break;
				}
				if (!claim->cursor.active && !sift_fsm_quarantine_backpressure(rel))
					(void) sift_compact_pack_tails(rel);
				if (index || store->opts.vacuum_truncate)
				{
					SiftMaintCursor cursor = claim->cursor;

					shrink = sift_f2_vac_shrink_tail(rel, horizon, hot_cut, &cursor);
					if (shrink.standby_skipped)
						break;
					bool more = sift_maint_tail_cycle_more(&cursor);

					if (shrink.lock_skipped)
					{
						if (sift_worker_paced())
							sift_pacer_note_lock_yield(RelationGetRelid(rel));
						r = SIFT_MSTEP_BUSY;
					}
					else if (more || sift_maint_step_spent(budget))
						r = SIFT_MSTEP_MORE;
					if (cursor.active || claim->cursor.active)
						sift_maint_set_cursor(claim, &cursor);
				}
				break;
			case SIFT_MK_TRACK_SEAL:
			case SIFT_MK_TRACK_PROBE:
				sift_maint_stage(SIFT_PHASE_TRACK_SEAL, 0, 1);
				r = sift_f2_track_seal_step(rel, true, claim->kind == SIFT_MK_TRACK_PROBE, claim->enqueued_at);
				sift_maint_stage(SIFT_PHASE_TRACK_SEAL, r == SIFT_MSTEP_DONE, 1);
				break;
			default:
				break;
		}
	}
	PG_FINALLY();
	{
		sift_maint_ring = prev_ring;
		MemoryContextSwitchTo(caller);
		sift_colz_cctx_release();
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
	if (shrink.standby_skipped)
		sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
	else if ((r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE) && (written > 0 || progress || (claim->kind != SIFT_MK_SLAB_FLUSH && sift_maint_step_bytes() > started)) && (!index || rel->rd_index->indisvalid))
		sift_col_meta_note_ok(rel, job_of(claim->kind), start, claim->kind == SIFT_MK_SLAB_FLUSH);
	return r;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_policy);

Datum
sift_test_f2_policy(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	int			kind = PG_GETARG_INT32(1);
	int			n = 0;

	if (kind == SIFT_MK_TAIL_SHRINK)
		n = tail_tier(rel) >= 0;
	else
	{
		if (PG_GETARG_BOOL(2))
			sift_f2_rescan_rel(rel);
		foreach_ptr(SiftMaintReq, req, asked)
			if (req->rel == RelationGetRelid(rel) && req->kind == kind)
				n += req->part_id ? 1 : -1;
	}
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT32(n);
}

PG_FUNCTION_INFO_V1(sift_test_f2_maint_enqueue_part);
PG_FUNCTION_INFO_V1(sift_test_f2_claim_route);
PG_FUNCTION_INFO_V1(sift_test_f2_partlist_reads);

Datum
sift_test_f2_partlist_reads(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64((int64) sift_test_manifest_partlist_reads);
}

/* A worker finds a claimed partition by its key, so the request carries the key and the key must lead to the partition */
Datum
sift_test_f2_maint_enqueue_part(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftMaintReq req = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = PG_GETARG_INT32(1),.tier = PG_GETARG_INT32(4),
		.part_id = (uint64) PG_GETARG_INT64(2)};
	SiftPartitionEntry e;

	if (!sift_maint_part_parallel(req.kind, req.part_id))
		ereport(ERROR, errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("kind %d does not run on one partition", req.kind));
	f2t_arg_bound(fcinfo, 3, req.part_key.lo);
	if (!sift_manifest_find_entry(rel, req.part_id, req.part_key.lo, &e))
		ereport(ERROR, errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				errmsg("the key leads to partition " UINT64_FORMAT " of \"%s\", not " UINT64_FORMAT, e.part_id, RelationGetRelationName(rel), req.part_id));
	relation_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(sift_maint_enq_name(sift_maint_enqueue_here(&req))));
}

Datum
sift_test_f2_claim_route(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);
	SiftMaintClaim claim = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = PG_GETARG_INT32(1),
		.tier = SIFT_TIER_P1,.part_id = (uint64) PG_GETARG_INT64(2)};
	uint64		full;
	Datum		out[3];

	f2t_arg_bound(fcinfo, 3, claim.part_key.lo);
	full = sift_test_manifest_full_reads;
	claim_route_visits = 0;
	out[0] = Int64GetDatum(sift_f2_maint_step(rel, &claim));
	out[1] = Int64GetDatum(sift_test_manifest_full_reads - full);
	out[2] = Int64GetDatum(claim_route_visits);
	claim_route_visits = PG_UINT64_MAX;
	relation_close(rel, NoLock);
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(out, lengthof(out), INT8OID));
}
#endif
