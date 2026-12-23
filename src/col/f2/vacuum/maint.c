/*
 * col/f2/vacuum/maint.c - maintenance queue requests and background worker steps for a sift_col index or Format 2.0 sift_table.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "core/maint/options.h"
#include "core/derived.h"

#include "access/relation.h"
#include "access/xact.h"
#include "executor/instrument.h"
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

#include "col/f2/vacuum/tail.h"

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
		return sift_f2_vac_request_parts(rel, SIFT_MK_COMPACT_PART, SIFT_TIER_P0, e->l0_count, e->part_id, e->key_lo, true, 0);
	if (e->l0_count >= l0_threshold(rel))
		return sift_f2_vac_request_parts(rel, SIFT_MK_COMPACT_PART, SIFT_TIER_P1, e->l0_count, e->part_id, e->key_lo, true, 0);
	if ((!keep_dead && single_dead_l0(rel, e)) || cdpages >= SIFT_COL_DELTA_FOLD_MAX_PAGES)
		return sift_f2_vac_request_parts(rel, SIFT_MK_COMPACT_PART, SIFT_TIER_P1, 0, e->part_id, e->key_lo, false, 0);
	if (planned || (!keep_dead && partition_dead_due(rel, e)) || cdpages > 0)
		return sift_f2_vac_request_parts(rel, SIFT_MK_COMPACT_L2, SIFT_TIER_P2, 0, e->part_id, e->key_lo, false, 0);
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
	const uint32 settle_min = sift_derived_base_has_derived(rel) ? 1 : 2;

	sift_f2_maint_note_parts(rel, entries, n, false);
	for (int i = 0; i < n; i++)
	{
		bool		urgent = entries[i].l0_count > l0_threshold(rel);
		SiftMaintKind kind;

		waits |= !urgent && entries[i].l0_count > 0;
		if (entries[i].l0_count >= settle_min)
			sift_f2_maint_request_settle(rel, entries[i].part_id, entries[i].key_lo);
		if (!sift_compact_light_maybe(&entries[i], &cut, keep_dead))
			continue;
		if (!FullTransactionIdIsValid(horizon))
			horizon = sift_standby_safe_horizon(rel, false);
		if (!partition_compact_due(rel, store, &entries[i], horizon, cut, keep_dead, &kind))
			continue;
		if (urgent && kind == SIFT_MK_COMPACT_PART)
		{
			SiftPacerTier tier = entries[i].l0_count >= SIFT_COMPACT_L0_MAX ? SIFT_TIER_P0 : SIFT_MAINT_TIER_DEFAULT;

			(void) sift_f2_vac_request_parts(rel, kind, tier, 1000 + entries[i].l0_count, entries[i].part_id, entries[i].key_lo, true, horizon.value);
		}
		else
			(void) sift_f2_maint_request(rel, kind, entries[i].part_id, entries[i].key_lo);
	}
	if (waits && sift_f2_l0_crowded(rel))
		(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, 0, NULL);
}

void
sift_f2_maint_note_parts(Relation rel, const SiftPartitionEntry *entries, int n, bool after_fold)
{
	for (int i = 0; i < n; i++)
	{
		const SiftPartitionEntry *e = &entries[i];

		(void) sift_f2_vac_request_compact(rel, e, false);
		if (after_fold && sift_part_l0_head(rel, e) != InvalidBlockNumber)
			(void) sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id, e->key_lo);
	}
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

			if (sift_l0_slab_due(rel, e, horizon).state != SIFT_SLAB_ABSENT)
				(void) sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, e->part_id, e->key_lo);
			if (sift_pend_del_worker_ready(rel, e, true))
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

bool
sift_f2_request_tail_if_due(Relation rel)
{
	int			tier = tail_tier(rel);
	bool		urgent = tier == SIFT_TIER_P1;

	return tier < 0 || sift_f2_vac_request_parts(rel, SIFT_MK_TAIL_SHRINK, tier, urgent ? 5000 : 0, 0, NULL, urgent, 0);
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

/* An idle partition merges its leftover level 0 parts once the settle has flushed its slab; a lone part settles only when a derived index reads this base */
static bool
settle_due(Relation rel, const SiftPartitionEntry *e, FullTransactionId horizon)
{
	const uint32 min_l0 = sift_derived_base_has_derived(rel) ? 1 : 2;

	return e->l0_count >= min_l0 && sift_l0_slab_due(rel, e, horizon).state == SIFT_SLAB_ABSENT;
}

#ifdef SIFT_TESTING
static uint64
l0_bytes(Relation rel, const SiftPartitionEntry *e)
{
	int			np;
	uint64		bytes = 0;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);

	for (int i = 0; i < np; i++)
		bytes += parts[i].level == 0 ? parts[i].nbytes : 0;
	pfree(parts);
	return bytes;
}
#endif

static SiftMaintStep
compact_walk(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, FullTransactionId horizon, SiftCompactCut cut,
			 MemoryContext cx, MemoryContext plan, uint64 *written, bool *progress, bool backpressure, bool keep_dead, SiftPartitionEntry *target, SiftMaintCursor *cursor)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_walk_visits, count));
	const bool	whole = claim->part_id == 0;
	const bool	settle = claim->kind == SIFT_MK_L0_SETTLE;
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
			if (e->nparts == 0 || (settle && !settle_due(rel, e, horizon)))
				continue;
			MemoryContextSwitchTo(plan);
			sift_maint_stage(SIFT_PHASE_SCAN, i, mr.n);
			compact = (cursor->compact_part == e->part_id ? cursor->compact : 0) | (settle ? SIFT_COMPACT_SETTLE_L0 : 0);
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
				else if (claim->tier == SIFT_TIER_P1 && sift_worker_paced() && e->l0_count < l0_threshold(rel) &&
						 !(!keep_dead && single_dead_l0(rel, e)) && !(e->l0_count >= 2 && sift_f2_l0_crowded(rel)) && sift_pacer_defer(SIFT_TIER_P2, RelationGetRelid(rel)))
				{
					sift_maint_skip(SIFT_SKIP_PACER_OLTP);
					step = SIFT_MSTEP_DEFERRED;
				}
				else
				{
#ifdef SIFT_TESTING
					const uint64 l0_before = settle ? l0_bytes(rel, e) : 0, wal = pgWalUsage.wal_bytes, out = *written;
					const int64 fpi = pgWalUsage.wal_fpi;
#endif
					step = sift_f2_vac_compact_partition(rel, spec, e, horizon, cut, cx, sift_f2_step_budget(),
														 written, claim, false, backpressure, keep_dead, compact, &here);
#ifdef SIFT_TESTING
					SiftPartitionEntry after;

					if (settle && sift_manifest_find_entry(rel, e->part_id, e->key_lo, &after))
						elog(DEBUG1, "sift l0 settle part=" UINT64_FORMAT " merged=" UINT64_FORMAT " written=" UINT64_FORMAT " wal=" UINT64_FORMAT " fpi=" INT64_FORMAT,
							 e->part_id, l0_before - l0_bytes(rel, &after), *written - out, pgWalUsage.wal_bytes - wal, pgWalUsage.wal_fpi - fpi);
#endif
				}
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
	{
		sift_maint_skip(SIFT_SKIP_BUDGET_EXHAUSTED);
		return SIFT_MSTEP_DEFERRED;
	}
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		plan = sift_mem_allocset_create(CurrentMemoryContext, "sift compaction plan");
		r = compact_walk(rel, spec, claim, horizon, cut, cx, plan, written, progress, backpressure, keep_dead, &target, &cursor);
		MemoryContextDelete(plan);
		if (target.part_id != 0)
		{
			SiftPartitionEntry fresh;

			sift_f2_vac_seal_parts(rel, horizon, &target, NULL);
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
		sift_fsm_reclaim_maintenance(rel);
		chain_after_compaction(rel, merge_due, backpressure && sift_fsm_quarantine_backpressure(rel));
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

		sift_f2_maint_note_parts(rel, mr.entries, mr.n, true);
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
}

/* Flushes the due slabs of the claim; a slab that waits on a reader keeps the job, deferred until the reader's horizon passes */
static SiftMaintStep
flush_slabs(Relation rel, const SiftPartSpec *spec, const SiftMaintClaim *claim, FullTransactionId horizon, uint64 budget, bool *progress)
{
	SiftManifestRead mr = maint_read_claim(rel, claim);
	FullTransactionId wait_xid = InvalidFullTransactionId;
	SiftMaintStep r = SIFT_MSTEP_DONE;

	for (int i = 0; i < mr.n; i++)
	{
		SiftSlabDue slab = sift_l0_slab_due(rel, &mr.entries[i], horizon);

		if (slab.state == SIFT_SLAB_WAITING && FullTransactionIdFollows(slab.wait_xid, wait_xid))
			wait_xid = slab.wait_xid;
		if (slab.state != SIFT_SLAB_DUE)
			continue;
		sift_maint_stage(SIFT_PHASE_SCAN, i, mr.n);
		if (sift_maint_step_spent(budget))
		{
			r = SIFT_MSTEP_MORE;
			break;
		}
		if (sift_l0_slab_flush_at(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec, slab.head))
			*progress = true;
		else
			r = SIFT_MSTEP_MORE;
		sift_vacuum_delay_point();
		sift_f2_pace_pay();
	}
	pfree(mr.entries);
	if (sift_maint_step_spent(budget))
		return SIFT_MSTEP_MORE;
	if (r == SIFT_MSTEP_MORE && !*progress)
		return SIFT_MSTEP_BUSY;
	if (r == SIFT_MSTEP_DONE && FullTransactionIdIsValid(wait_xid))
	{
		sift_maint_skip_until(SIFT_SKIP_SNAPSHOT_HELD, wait_xid.value);
		return SIFT_MSTEP_DEFERRED;
	}
	return r;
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
				if (!index || rel->rd_index->indisvalid)
					r = flush_slabs(rel, spec, claim, horizon, budget, &progress);
				break;
			case SIFT_MK_PEND_DEL_FOLD:
				mr = maint_read_claim(rel, claim);
				for (int i = 0; i < mr.n; i++)
					if (sift_pend_del_worker_ready(rel, &mr.entries[i], claim->tier == SIFT_TIER_P0))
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
				sift_fsm_reclaim_maintenance(rel);
				note_pend_del_parts(rel, claim);
				if (sift_maint_here_available())
					(void) sift_f2_request_tail_if_due(rel);
				break;
			case SIFT_MK_L0_SETTLE:
				r = flush_slabs(rel, spec, claim, horizon, budget, &progress);
				if (r == SIFT_MSTEP_DONE)
					r = compact_part_step(rel, spec, claim, horizon, cut, cx, &written, &progress, sift_fsm_quarantine_backpressure(rel), keep_dead);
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
					(void) sift_compact_pack_tails(rel);
				sift_fsm_reclaim_maintenance(rel);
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
				if (!(sift_col_meta_read(rel).common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
					break;
				if (sift_maint_standby_blocks_tail())
				{
					shrink.standby_skipped = true;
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
		if (r == SIFT_MSTEP_DONE && !shrink.standby_skipped && sift_fsm_stats_fast(rel).struct_pending_blocks > 0)
		{
			SiftFsmQuarantinePeek peek;

			sift_fsm_reclaim_maintenance(rel);
			peek = sift_fsm_quarantine_peek(rel);
			if (peek.struct_pending_blocks > 0 && !peek.struct_reader_blocked && !peek.struct_replay_blocked)
				r = SIFT_MSTEP_DEFERRED;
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
	{
		sift_maint_note_tail_deferred(claim->db);
		sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
	}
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
		n = sift_f2_vac_asked(RelationGetRelid(rel), kind);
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
				int			np;
				SiftPartDesc *parts;

				memcpy(claim->part_key.lo, mr.entries[i].key_lo, sizeof(claim->part_key.lo));
				parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);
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
	SiftMaintStep step;

	claim.kind = has_sub_l2_parts(rel, &claim) && tier < SIFT_TIER_P2 ? SIFT_MK_COMPACT_PART : SIFT_MK_COMPACT_L2;
	step = sift_f2_maint_step(rel, &claim);
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(names[step]));
}
#endif
