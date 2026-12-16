/*
 * table/f2/vacuum.c - VACUUM of a sift_table: the freeze that moves pg_class.relfrozenxid, the cleanup of the secondary indexes, and ANALYZE.
 *
 * The steps are those of a heap VACUUM in the order the heap keeps: the aged slabs and pending deletes are written out and folded, the addresses of the rows that are dead for every
 * snapshot (a delete that committed before the horizon, an insert that aborted) are given to the indexes in batches that fit the maintenance budget, then the parts that hold such
 * rows are compacted and the deletion vectors settled (a crash between the two leaves rows with an index entry and no address to find it by, so no part is rewritten before the indexes
 * let go of its dead rows), and last the oldest transaction id any page of the table still holds is computed again and becomes relfrozenxid.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/derived.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/tidstore.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "commands/progress.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "col/compress.h"
#include "core/compat.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/f2/progress.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "core/cmp.h"
#include "core/f2/walk.h"
#include "core/horizon.h"
#include "core/page_io.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/wal_conflict.h"
#include "core/u64set.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/lock/mxid.h"
#include "table/f2/vac_order.h"
#include "table/f2/vac_runs.h"
#include "col/f2/f2.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/vacuum/parallel.h"
#include "table/f2/tbl.h"
#include "table/f2/vacuum_index.h"
#include "table/f2/vm/vm.h"

#define SIFT_VAC_L0_FLUSH_ROWS 2048

/* The position of heap_blks_scanned inside a part, in steps of a part */
#define VAC_PROGRESS_STEPS	1024

typedef struct VacCtx
{
	MemoryContext cx;
	Relation	rel;
	Relation   *indexes;
	int			nindexes;
	IndexBulkDeleteResult **stats;
	BufferAccessStrategy strategy;
	uint64	   *tids;
	uint32		ntids;
	uint32		cap;
	uint64		total_dead;
	int			batches;
	int			parts_done;
	int			parts_total;
	BlockNumber nblocks;
} VacCtx;

typedef struct VacReapCtx
{
	TidStore   *ts;
	const SiftVmOrphanPrep *prep;
	SiftVacOrphanBatch orphans;
} VacReapCtx;

static bool
tid_reaped(ItemPointer itemptr, void *state)
{
	VacReapCtx *reap = state;

	return TidStoreIsMember(reap->ts, itemptr) ||
		(sift_tbl_vm_orphan_prep_reaped(itemptr, reap->prep) && sift_tbl_vacuum_orphan_batch_take(&reap->orphans, itemptr));
}

static uint64
vc_max_bytes(void)
{
	return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
}

static uint32
vc_max_tids(int nindexes)
{
	const uint64 mem_limit = Max(1024, Min(vc_max_bytes() / 2, MaxAllocSize) / sizeof(uint64));

	const uint64 step_limit = sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), nindexes);

	return (uint32) Min(mem_limit, step_limit);
}

static TidStore *
batch_store(const VacCtx *vc)
{
	/* MEM[MEM-TBL-03]: table vacuum dead TIDs (sorted array <= mwm/2 + TidStore <= mwm/2; was 2x mwm) */
	TidStore   *ts = TidStoreCreateLocal(vc_max_bytes() / 2, true);
	OffsetNumber offsets[MaxHeapTuplesPerPage];
	uint32		i = 0;

	while (i < vc->ntids)
	{
		BlockNumber blk = (BlockNumber) (vc->tids[i] >> 16);
		int			n = 0;

		for (; i < vc->ntids && (BlockNumber) (vc->tids[i] >> 16) == blk && n < MaxHeapTuplesPerPage; i++)
			if (n == 0 || offsets[n - 1] != (OffsetNumber) (vc->tids[i] & 0xFFFF))
				offsets[n++] = (OffsetNumber) (vc->tids[i] & 0xFFFF);
		TidStoreSetBlockOffsets(ts, blk, offsets, n);
	}
	return ts;
}

static bool
flush_batch(VacCtx *vc, const SiftVmOrphanPrep *prep)
{
	const uint64 cap = sift_f2_step_budget();
	const uint64 limit = sift_tbl_vacuum_tid_limit(cap, vc->nindexes);
	MemoryContext old;
	VacReapCtx	reap = {.prep = prep};

	if (!sift_maint_step_can_write_est(cap, vc->ntids * sift_tbl_vacuum_tid_cost(vc->nindexes), false))
		return false;
	old = MemoryContextSwitchTo(vc->cx);
	pg_qsort(vc->tids, vc->ntids, sizeof(uint64), sift_cmp_u64);
	reap.ts = batch_store(vc);
	if (prep != NULL)
		sift_tbl_vacuum_orphan_batch_init(&reap.orphans, limit == UINT64_MAX ? limit : limit - vc->ntids);
	sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_VACUUM_INDEX);
	sift_f2_vacuum_progress_indexes(vc->nindexes, 0);
	for (int i = 0; i < vc->nindexes; i++)
	{
		IndexVacuumInfo ivinfo = {.index = vc->indexes[i],.heaprel = vc->rel,.estimated_count = true,.message_level = DEBUG2,.strategy = vc->strategy};

		vc->stats[i] = index_bulk_delete(&ivinfo, vc->stats[i], tid_reaped, &reap);
		sift_f2_vacuum_progress_indexes(vc->nindexes, i + 1);
	}
	if (prep != NULL)
		sift_tbl_vacuum_orphan_batch_free(&reap.orphans);
	TidStoreDestroy(reap.ts);
	vc->total_dead += vc->ntids;
	vc->ntids = 0;
	vc->batches++;
	sift_f2_vacuum_progress_dead(vc->total_dead, 0, vc_max_bytes(), vc->batches);
	MemoryContextSwitchTo(old);
	sift_f2_pace_pay();
	return !reap.orphans.deferred;
}

static void
grow_tids(VacCtx *vc, uint32 max)
{
	const uint32 cap = Min(Max(1024, vc->cap * 2), max);

	vc->tids = vc->tids == NULL ? MemoryContextAlloc(vc->cx, sizeof(uint64) * cap) : repalloc(vc->tids, sizeof(uint64) * cap);
	vc->cap = cap;
}

void
sift_tbl_f2_vacuum_dead_tids(void *vac_ctx, const uint64 *tids, uint32 ntids)
{
	VacCtx *vc = vac_ctx;
	uint32		max = vc_max_tids(vc->nindexes);

	for (uint32 i = 0; i < ntids;)
	{
		if (max == 0)
		{
			(void) sift_maint_step_can_write_est(sift_f2_step_budget(), sift_tbl_vacuum_tid_cost(vc->nindexes), false);
			return;
		}
		if (vc->ntids >= max)
		{
			if (!flush_batch(vc, NULL))
				return;
			max = vc_max_tids(vc->nindexes);
			continue;
		}
		if (vc->ntids == vc->cap)
			grow_tids(vc, max);
		vc->tids[vc->ntids++] = tids[i++];
	}
	sift_f2_vacuum_progress_dead(vc->total_dead + vc->ntids, (uint64) vc->ntids * sizeof(uint64), vc_max_bytes(), vc->batches);
}

/* The writers of a part are asked once each: its rows come from a few transactions interleaved, and every question of the process array takes ProcArrayLock */
static bool
aborted(SiftXidHorizonCache *hc, TransactionId xid)
{
	return sift_xid_horizon_status(hc, xid) == SIFT_H_ABORTED;
}

static bool
settled_delete(const SiftDvXmaxEntry *e, TransactionId oldest)
{
	return !TransactionIdIsNormal(e->xmax) || (TransactionIdPrecedes(e->xmax, oldest) && TransactionIdDidCommit(e->xmax));
}

/* The addresses of the rows of granule g that are dead for every snapshot, in tids (rows is the scratch of the walk); how many. A granule with no row in doubt is not read: one that is frozen and has no delete, or that one transaction wrote and has none either */
static uint32
granule_dead(Relation rel, SiftF2PartPin *pin, uint32 g, TransactionId oldest, SiftXidHorizonCache *hc, uint16 *rows, uint64 *tids)
{
	const SiftGranuleDesc *gd = &pin->gdir[g];
	const SiftDvGran *dvg = sift_f2_pin_dv_granule(rel, pin, g);
	const bool	frozen = (gd->flags & SIFT_GDESC_ALL_FROZEN) != 0,
				single = (gd->flags & SIFT_GDESC_SINGLE_XACT) != 0;
	const bool	single_aborted = !frozen && single && aborted(hc, XidFromFullTransactionId(gd->min_xid));
	SiftRowVer *vers;
	uint32		n = 0;

	if (dvg == NULL && (frozen || (single && !single_aborted)))
		return 0;
	vers = frozen || single ? NULL : sift_part_read_vers(rel, pin->part, pin->gdir, g);
	if (frozen || (single && !single_aborted))
	{
		for (int i = 0; i < dvg->ndead; i++)
			if (settled_delete(&dvg->xmax[i], oldest))
				rows[n++] = dvg->rows[i];
	}
	else
	{
		SiftDvCursor cursor;

		sift_dv_cursor_init(&cursor, dvg);
		for (uint16 r = 0; r < gd->nrows; r++)
		{
			const SiftDvXmaxEntry *x = sift_dv_cursor_find(&cursor, r);

			if (single_aborted || aborted(hc, vers[r].xmin) || (x != NULL && settled_delete(x, oldest)))
				rows[n++] = r;
		}
	}
	if (n > 0)
	{
		sift_f2_pin_granule_tids(rel, pin, g, tids);
		for (uint32 i = 0; i < n; i++)
			tids[i] = tids[rows[i]];
	}
	return n;
}

/* The pin of a part that VACUUM reads once, to find its dead rows or settle its deletion vector, is not cached: the cache of pins keeps nothing of a part about to be rewritten */
static void
collect_part(VacCtx *vc, SiftF2Store *store, const SiftPartitionEntry *e, const SiftPartDesc *d, TransactionId oldest)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open_uncached(vc->rel, store, d, (uint32) e->part_id));
	MemoryContext gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift table vacuum granule");
	uint64	   *tids = palloc(sizeof(uint64) * SIFT_GRANULE_ROWS);
	uint16	   *rows = palloc(sizeof(uint16) * SIFT_GRANULE_ROWS);
	SiftXidHorizonCache hc;
	const uint64 budget = sift_f2_step_budget();

	sift_xid_horizon_init(&hc, sift_xid_fxid_at(ReadNextFullTransactionId(), oldest));
	for (uint32 g = 0; g < pin->part->hdr.ngranules && !sift_maint_step_spent(budget); g++)
	{
		MemoryContext old = MemoryContextSwitchTo(gcx);
		uint32		n = granule_dead(vc->rel, pin, g, oldest, &hc, rows, tids);

		MemoryContextSwitchTo(old);
		MemoryContextReset(gcx);
		if (n > 0)
			store->host->on_vacuum_dead_tids(vc, tids, n);
		sift_f2_vacuum_progress_scanned(Min(vc->parts_done * VAC_PROGRESS_STEPS + (int) ((uint64) VAC_PROGRESS_STEPS * (g + 1) / pin->part->hdr.ngranules),
											vc->parts_total * VAC_PROGRESS_STEPS), vc->parts_total * VAC_PROGRESS_STEPS);
		sift_vacuum_delay_point();
	}
	sift_f2_pin_unhold(pin);
	MemoryContextDelete(gcx);
	pfree(tids);
	pfree(rows);
}

static FullTransactionId chain_oldest(Relation rel, uint64 part_id, BlockNumber head, SiftPageType type, FullTransactionId lowest);
static FullTransactionId slab_oldest(Relation rel, uint64 part_id, BlockNumber head, FullTransactionId lowest);

static bool
slab_flush_due(Relation rel, const SiftPartitionEntry *cand, const SiftPartTailView *tv, FullTransactionId oldest_fx, FullTransactionId raw_oldest_fx, bool aggressive, bool explicit_maintain)
{
	if (tv->l0_head == InvalidBlockNumber)
		return false;
	if (aggressive || explicit_maintain)
		return true;
	if (tv->pd_head != InvalidBlockNumber)
		return FullTransactionIdPrecedes(slab_oldest(rel, cand->part_id, tv->l0_head, oldest_fx), oldest_fx);
	return FullTransactionIdPrecedes(slab_oldest(rel, cand->part_id, tv->l0_head, raw_oldest_fx), raw_oldest_fx) &&
		(!AmAutoVacuumWorkerProcess() || sift_l0_slab_rows(rel, cand->part_id, tv->l0_head) >= SIFT_VAC_L0_FLUSH_ROWS);
}

/* First pass of a partition: what is written out and folded, and the addresses of the rows that are dead for everyone, queued for the indexes */
static void
collect_partition(VacCtx *vc, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest_fx, FullTransactionId raw_oldest_fx, bool aggressive, bool explicit_maintain)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, collect_partition_visits, count));
	Relation	rel = vc->rel;
	SiftPartitionEntry e;
	SiftPartTailView tv;
	SiftSourceCursor cursor;
	SiftSourcePage page;
	const uint64 budget = sift_f2_step_budget();

	sift_part_tail_read(rel, cand, &tv);
	/* STOR[STOR-TBL-03]: L0 slab + pend_del vacuum horizon (40B+96B+raw rows / 16B/del; oldest_fx vs freeze_fx) */
	if (slab_flush_due(rel, cand, &tv, oldest_fx, raw_oldest_fx, aggressive, explicit_maintain))
		sift_l0_slab_flush(rel, cand->part_id, cand->key_lo, &store->spec);
	if (!sift_maint_step_spent(budget) && tv.pd_head != InvalidBlockNumber &&
		(aggressive || FullTransactionIdPrecedes(chain_oldest(rel, cand->part_id, tv.pd_head, SIFT_PT_PEND_DEL, oldest_fx), oldest_fx)))
		sift_del_bulk(rel, cand->part_id, cand->key_lo, NULL, 0, true, &store->spec);
	(void) sift_dv_consolidate(rel, cand->part_id, cand->key_lo);
	if (!sift_maint_step_spent(budget) && tv.has_col_delta)
		(void) sift_col_delta_gc(rel, cand->part_id, cand->key_lo, oldest_fx);
	if (!sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e))
		return;
	sift_source_begin(&cursor, &e);
	while (!sift_maint_step_spent(budget) && sift_source_next(rel, &e, &cursor, &page))
		for (uint32 i = 0; i < page.n && !sift_maint_step_spent(budget); i++)
		{
			const SiftPartDesc *d = &page.parts[i];

			if (vc->nindexes > 0 && (d->ndead > 0 || (d->flags & SIFT_PART_FLAG_UNFROZEN)))
				collect_part(vc, store, &e, d, XidFromFullTransactionId(oldest_fx));
			sift_f2_vacuum_progress_scanned(Min(++vc->parts_done, vc->parts_total) * VAC_PROGRESS_STEPS, vc->parts_total * VAC_PROGRESS_STEPS);
		}
	sift_source_close(&cursor);
}

static void
collect_all(VacCtx *vc, SiftF2Store *store, const SiftManifestRead *mr, FullTransactionId oldest_fx, FullTransactionId raw_oldest_fx, bool aggressive, bool explicit_maintain)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift table vacuum partition");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint64 budget = sift_f2_step_budget();

	for (int i = 0; i < mr->n && !sift_maint_step_spent(budget); i++)
	{
		sift_vacuum_delay_point();
		collect_partition(vc, store, &mr->entries[i], oldest_fx, raw_oldest_fx, aggressive, explicit_maintain);
		MemoryContextReset(cx);
		sift_f2_pace_pay();
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* One compaction of the group (a join of its parts when join), in a context of its own that goes with it; the bytes it wrote */
static uint64
compact_group(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e,
			  const uint64 *gens, int ngens, bool join, bool keep_level, bool keep_dead, FullTransactionId oldest_fx)
{
	SiftCompactResult res = {0};

	(void) sift_f2_vac_compact_group(rel, &store->spec, e, gens, ngens, join ? SIFT_COMPACT_JOIN_ONLY : SIFT_COMPACT_TRY_JOIN, keep_level, keep_dead,
									sift_f2s_bridge_needed(rel), oldest_fx, sift_f2_store_cut(store), NULL, &res, NULL);
	return res.bytes_out;
}

/*
 * The parts to compact, the oldest transaction first, in groups that a half of the budget holds (a part that is more than it holds goes alone), each group in one commit of the partition:
 * a crash or a cancel between two keeps what the commits before it did, and the oldest transaction a partition holds only goes up. Once the pass has written sift.vacuum_rewrite_limit
 * the rest waits for the next VACUUM.
 */
static void
compact_chunks(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, bool keep_dead, FullTransactionId oldest_fx, uint64 *rewrite_left)
{
	const SiftPartDesc **chosen = palloc(sizeof(SiftPartDesc *) * ngens);
	bool	   *attached = palloc(sizeof(bool) * ngens);
	uint64	   *group = palloc(sizeof(uint64) * ngens);
	const uint64 budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
	const uint64 output_budget = sift_f2_vac_output_budget();
	SiftU64Set	want;
	int			n = 0;

	sift_u64set_init(&want, ngens);
	for (int i = 0; i < ngens; i++)
		(void) sift_u64set_add(&want, gens[i]);
	for (int i = 0; i < np; i++)
		if (sift_u64set_has(&want, parts[i].part_gen))
			chosen[n++] = &parts[i];
	sift_u64set_free(&want);
	qsort(chosen, n, sizeof(SiftPartDesc *), sift_vac_by_age);
	sift_vac_order_chunks(chosen, n, attached);
	for (int i = 0; i < n && *rewrite_left > 0 && !sift_maint_step_spent(sift_f2_step_budget());)
	{
		uint64		mem = 0,
					output = 0,
					written;
		int			k = 0;

		CHECK_FOR_INTERRUPTS();

		for (; i < n; i++, k++)
		{
			if (k > 0 && !attached[i] && (output + chosen[i]->nbytes > output_budget || mem + sift_vac_part_mem(chosen[i]) > budget))
				break;
			group[k] = chosen[i]->part_gen;
			mem += sift_vac_part_mem(chosen[i]);
			output += chosen[i]->nbytes;
		}
		if (!sift_f2_vac_can_rewrite(output, k))
			break;
		written = compact_group(rel, store, e, group, k, false, false, keep_dead, oldest_fx);
		*rewrite_left -= Min(written, *rewrite_left);
	}
	pfree(chosen);
	pfree(attached);
	pfree(group);
}

/* What the plan of the partition rewrites of the parts the compaction left (the level-1 parts of a bulk insert, the parts of the last level that a small budget wrote one granule each): the groups as it makes them, each in one commit */
static void
compact_planned(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, const SiftPartDesc *before, int nbefore, bool keep_dead, FullTransactionId oldest_fx, uint64 *rewrite_left)
{
	SiftPartitionEntry e;
	int			np,
				ngroups;
	SiftPartDesc *parts;
	SiftCompactGroup *groups;
	SiftCompactCut cut = sift_f2_store_cut(store);
	const uint64 budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), sift_f2_vac_output_budget());

	if (!sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e))
		return;
	parts = sift_manifest_read_parts(rel, &e, &np);

	groups = sift_compact_plan_rewrites_cut(parts, np, before, nbefore, budget, &cut, &ngroups);
	for (int k = 0; k < ngroups && *rewrite_left > 0; k++) {
		uint64		written;

		if (!sift_f2_vac_can_rewrite(groups[k].output_bytes, groups[k].n))
			break;

		CHECK_FOR_INTERRUPTS();
		written = compact_group(rel, store, &e, groups[k].gens, groups[k].n, groups[k].join, groups[k].keep_level, keep_dead, oldest_fx);
		*rewrite_left -= Min(written, *rewrite_left);
	}
}

/* Second pass, once the indexes have given up the addresses of the first: the deletion vectors are settled, the parts sealed and the ones with dead or old rows compacted, which drops the rows the indexes no longer point at */
static void
settle_partition(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest_fx, FullTransactionId raw_oldest_fx, FullTransactionId target_fx, bool aggressive, bool keep_dead, uint64 *rewrite_left)
{
	SiftPartitionEntry e;
	int			np;
	SiftPartDesc *parts;
	uint64	   *gens = NULL,
			   *settle = NULL;
	int			ngens = 0,
				nsettle = 0;
	SiftXidHorizonCache seal_hc;
	uint64		before_left = *rewrite_left;
	double		dead_scale = sift_f2_compact_policy(rel).dead_scale;

	if (!sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e))
		return;
	parts = sift_manifest_read_parts(rel, &e, &np);
	sift_xid_horizon_init(&seal_hc, raw_oldest_fx);
	for (int i = 0; i < np; i++)
	{
		if (sift_vac_needs_compaction(&parts[i], target_fx, dead_scale, keep_dead))
		{
			gens = gens == NULL ? palloc(sizeof(uint64) * np) : gens;
			gens[ngens++] = parts[i].part_gen;
		}
		else
		{
			settle = settle == NULL ? palloc(sizeof(uint64) * np) : settle;
			settle[nsettle++] = parts[i].part_gen;
		}
	}
	sift_f2_vac_settle_or_seal_parts(rel, &e, false, settle, nsettle, true, oldest_fx, &seal_hc, NULL, 0);
	if ((e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
	{
		bool		fold_short = aggressive || !AmAutoVacuumWorkerProcess();

		gens = gens == NULL ? palloc(sizeof(uint64) * np) : gens;
		ngens = sift_col_delta_fold_gens(rel, &e, parts, np, oldest_fx, fold_short, gens, ngens);
	}
	if (ngens > 0)
		compact_chunks(rel, store, &e, parts, np, gens, ngens, keep_dead, oldest_fx, rewrite_left);
	compact_planned(rel, store, &e, parts, np, keep_dead, oldest_fx, rewrite_left);
	if (*rewrite_left < before_left)
		sift_f2_vac_settle_or_seal_parts(rel, &e, true, NULL, 0, false, oldest_fx, &seal_hc, NULL, 0);
	if ((e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
		(void) sift_col_delta_gc(rel, e.part_id, e.key_lo, oldest_fx);
}

bool
sift_vac_settle(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest,
				FullTransactionId raw, FullTransactionId target, bool aggressive, bool keep_dead, uint64 *left)
{
	bool		plan = false, deferred = false, held = IsInParallelMode() || IsParallelWorker();

	sift_vacuum_delay_point();
	if (held || !(*left && !keep_dead && sift_vac_stage(rel, store, cand, oldest, raw, target, left, &plan, &deferred)) || plan)
	{
		sift_part_lock_acquire(rel, cand->part_id, SIFT_PART_COMPACT, ExclusiveLock, false);
		if (!held || !(*left && !keep_dead && sift_vac_stage(rel, store, cand, oldest, raw, target, left, &plan, &deferred)) || plan)
			plan ? compact_planned(rel, store, cand, NULL, 0, false, oldest, left) : settle_partition(rel, store, cand, oldest, raw, target, aggressive, keep_dead, left);
		sift_part_lock_release(rel, cand->part_id, SIFT_PART_COMPACT, ExclusiveLock);
	}
	sift_f2_pace_pay();
	return deferred;
}

/* A frozen or invalid id holds nothing back: only a normal transaction id older than lowest lowers it */
static FullTransactionId
older_normal(FullTransactionId lowest, FullTransactionId xid)
{
	return FullTransactionIdIsNormal(xid) && FullTransactionIdPrecedes(xid, lowest) ? xid : lowest;
}

/* The oldest transaction id the pages of a chain (micro-slab, pending deletes) hold in their headers, or lowest when none is older */
static FullTransactionId
chain_oldest(Relation rel, uint64 part_id, BlockNumber head, SiftPageType type, FullTransactionId lowest)
{
	SiftWalk	w = SIFT_WALK_INIT(rel, type == SIFT_PT_L0_SLAB ? "the micro-slab chain" : "the pending delete chain");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
		const char *data = SiftPageGetData(BufferGetPage(buf));
		const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) data;
		const SiftPendDelPageData *pd = (const SiftPendDelPageData *) data;
		bool		slab = type == SIFT_PT_L0_SLAB;

		sift_page_expect(rel, BufferGetPage(buf), blk, type, 0, (uint32) part_id);
		lowest = older_normal(lowest, slab ? sl->min_xid : pd->min_xid);
		blk = slab ? sl->next_blk : pd->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return lowest;
}

/* A page of a hot partition's directory: its shard slabs and pending deletes, and those of the directory it drains, each with the oldest id it holds */
static void
dir_page_oldest(void *ctx, BlockNumber blk pg_attribute_unused(), const char *pg)
{
	FullTransactionId *lowest = ctx;
	uint8		type = SiftPageGetOpaque((Page) pg)->type;

	if (type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg))
		*lowest = older_normal(*lowest, SIFT_L0_SL(pg)->min_xid);
	else if (type == SIFT_PT_PEND_DEL)
		*lowest = older_normal(*lowest, SIFT_L0_PD(pg)->min_xid);
}

/* The oldest id of the micro-slab: a chain, or the directory of a hot partition whose shard chains it heads */
static FullTransactionId
slab_oldest(Relation rel, uint64 part_id, BlockNumber head, FullTransactionId lowest)
{
	if (head == InvalidBlockNumber || !sift_l0_slab_is_dir(rel, part_id, head))
		return chain_oldest(rel, part_id, head, SIFT_PT_L0_SLAB, lowest);
	sift_l0_dir_pages(rel, part_id, head, dir_page_oldest, &lowest);
	return lowest;
}

/* The oldest deleter of a deletion vector that is not settled */
static FullTransactionId
dv_oldest(Relation rel, const SiftPartDesc *d, FullTransactionId lowest)
{
	Buffer		buf = sift_blk_read(rel, d->dv_blk, BUFFER_LOCK_SHARE);
	Page		pg = BufferGetPage(buf);
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) SiftPageGetData(pg);

	sift_page_expect(rel, pg, d->dv_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
	if (SiftPageGetUsed(pg) < sizeof(*h) || h->magic != SIFT_DV_MAGIC)
	{
		UnlockReleaseBuffer(buf);
		SIFT_SEG_CORRUPT(rel, d->part_gen, "The deletion vector at block %u has no header.", d->dv_blk);
	}
	if (!(h->flags & SIFT_DV_FLAG_ALL_SETTLED))
		lowest = older_normal(lowest, h->xid_min);
	UnlockReleaseBuffer(buf);
	return lowest;
}

/* The oldest transaction id the pages of a partition still hold, or lowest when none is older: what the summary of its parts says is not enough, it leaves out the micro-slab and the pending deletes */
static FullTransactionId
partition_oldest(Relation rel, const SiftPartitionEntry *e, FullTransactionId lowest)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, partition_oldest_visits, count));
	SiftSourceCursor cursor;
	SiftSourcePage page;
	SiftPartTailView tv;

	sift_part_tail_read(rel, e, &tv);
	lowest = slab_oldest(rel, e->part_id, tv.l0_head, lowest);
	lowest = chain_oldest(rel, e->part_id, tv.pd_head, SIFT_PT_PEND_DEL, lowest);
	if (tv.has_col_delta)
		lowest = older_normal(lowest, sift_col_delta_min_xid(rel, e));
	sift_source_begin(&cursor, e);
	while (sift_source_next(rel, e, &cursor, &page))
		for (uint32 j = 0; j < page.n; j++)
		{
			const SiftPartDesc *d = &page.parts[j];

			if (d->flags & SIFT_PART_FLAG_UNFROZEN)
				lowest = older_normal(lowest, d->min_xid);
			if (d->dv_blk != InvalidBlockNumber)
				lowest = dv_oldest(rel, d, lowest);
		}
	return lowest;
}

/* The oldest transaction id any page of the table still holds: what relfrozenxid may become */
static FullTransactionId
recompute_oldest(Relation rel, FullTransactionId oldest_fx)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	FullTransactionId lowest = oldest_fx;

	for (int i = 0; i < mr.n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		lowest = partition_oldest(rel, &mr.entries[i], lowest);
	}
	return lowest;
}

/* The oldest transaction a page still holds, or invalid when none is older than the horizon: the horizon moves with every VACUUM and is not worth a record of the metapage */
static void
store_oldest_active(Relation rel, FullTransactionId oldest, FullTransactionId horizon)
{
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	FullTransactionId held = FullTransactionIdPrecedes(oldest, horizon) ? oldest : InvalidFullTransactionId;
	SiftXlog	x;
	Page		p0;
	SiftColMetaPageData *m;

	if (FullTransactionIdEquals(SIFT_COL_META(BufferGetPage(buf))->oldest_active_xid, held))
	{
		UnlockReleaseBuffer(buf);
		return;
	}
	x = sift_xlog_start(rel);
	p0 = sift_xlog_register(&x, buf, 0);
	m = SIFT_COL_META(p0);
	m->oldest_active_xid = held;
	sift_meta_seal(p0, m->common.struct_size);
	sift_xlog_done(&x);
}

static void
update_relstats(Relation rel, FullTransactionId oldest, const struct VacuumCutoffs *cutoffs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	bool		fz,
				mz;
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	double		live = (double) (meta.total_rows - meta.total_dead),
				allvisfrac;
	BlockNumber relallvisible,
				relallfrozen;

	sift_tbl_vm_fractions(rel, nblocks, &relallvisible, &relallfrozen, &allvisfrac);
	sift_vac_update_relstats(rel, nblocks, live, relallvisible, relallfrozen, rel->rd_rel->relhasindex, XidFromFullTransactionId(oldest), cutoffs->OldestMxact, &fz, &mz, false);
	sift_pgstat_report_vacuum(rel, (PgStat_Counter) live, (PgStat_Counter) meta.total_dead, GetCurrentTimestamp());
}

/* A limit that wrapped below the first xid of a young cluster (epoch 0) is before every row: the epoch before 0 would turn it into the newest xid */
static FullTransactionId
cutoff_fx(FullTransactionId next, TransactionId xid)
{
	if (EpochFromFullTransactionId(next) == 0 && xid > XidFromFullTransactionId(next))
		return FullTransactionIdFromEpochAndXid(0, FirstNormalTransactionId);
	return FullTransactionIdFromAllowableAt(next, xid);
}

/* What the pages hold now, as far as it is known, becomes relfrozenxid at once (the statistics of the table are those of the end of the VACUUM): a VACUUM that does not end has moved it as far as it went */
static void
advance_frozenxid(Relation rel, FullTransactionId oldest, FullTransactionId horizon, const struct VacuumCutoffs *cutoffs)
{
	bool		fz,
				mz;
	Form_pg_class form = rel->rd_rel;

	store_oldest_active(rel, oldest, horizon);
	sift_vac_update_relstats(rel, form->relpages, form->reltuples, form->relallvisible, form->relallfrozen, form->relhasindex, XidFromFullTransactionId(oldest), cutoffs->OldestMxact, &fz, &mz, false);
}

static FullTransactionId
oldest_held(Relation rel, const SiftPartitionEntry *cand, FullTransactionId lowest)
{
	SiftPartitionEntry e;

	return sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e) ? partition_oldest(rel, &e, lowest) : lowest;
}

/*
 * The partitions are settled the one that holds the oldest transaction first, each in a context of its own, with the budget of rewriting of the pass shared: after each batch, the oldest of what
 * the partitions still hold (the settled ones as they are now, the others as they were) is relfrozenxid, if that is newer than it was.
 */
static bool
settle_all(Relation rel, SiftF2Store *store, const SiftManifestRead *mr, const struct VacuumCutoffs *cutoffs, FullTransactionId oldest_fx, FullTransactionId raw_oldest_fx, FullTransactionId target_fx, bool aggressive, bool keep_dead,
		   BlockNumber nblocks, int elevel, bool explicit_maintain)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, settle_all_visits, count));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift table vacuum partition");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftVacHeld	   *order = MemoryContextAlloc(old, sizeof(SiftVacHeld) * Max(mr->n, 1));
	FullTransactionId settled = oldest_fx,
				published = oldest_fx;
	const uint64 rewrite_budget = sift_vacuum_rewrite_budget(aggressive);
	uint64		rewrite_left = rewrite_budget;
	bool		deferred = false, parallel = false;
	SiftMaintWindow *window = NULL;

	if (explicit_maintain && mr->n > 1)
	{
		window = MemoryContextAllocZero(old, sizeof(*window));
		window->horizon = oldest_fx;
		window->raw = raw_oldest_fx;
		window->target = target_fx;
		window->aggressive = aggressive;
		window->keep_dead = keep_dead;
	}
	for (int i = 0; i < mr->n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		order[i] = (SiftVacHeld) {i, oldest_held(rel, &mr->entries[i], oldest_fx)};
		MemoryContextReset(cx);
	}
	qsort(order, mr->n, sizeof(SiftVacHeld), sift_vac_by_held);
	if (mr->n > 0)
		published = order[0].oldest;
	for (int k = 0; k < mr->n && !sift_maint_step_spent(sift_f2_step_budget()); k++)
	{
		const SiftPartitionEntry *cand = &mr->entries[order[k].part];
		FullTransactionId rest = k + 1 < mr->n ? order[k + 1].oldest : oldest_fx;
		FullTransactionId after;
		if (window && k % SIFT_MAINT_WINDOW == 0)
		{
			window->n = Min(mr->n - k, SIFT_MAINT_WINDOW);
			for (int j = 0; j < window->n; j++)
				window->entries[j] = mr->entries[order[k + j].part];
			parallel = sift_maint_window(rel, window);
		}
		if (parallel)
			deferred |= window->steps[k % SIFT_MAINT_WINDOW] != SIFT_MSTEP_DONE;
		else
			deferred |= sift_vac_settle(rel, store, cand, oldest_fx, raw_oldest_fx, target_fx, aggressive, keep_dead, &rewrite_left);
		pgstat_progress_update_param(PROGRESS_VACUUM_HEAP_BLKS_VACUUMED, (int64) nblocks * (k + 1) / mr->n);
		after = oldest_held(rel, cand, oldest_fx);
		settled = FullTransactionIdPrecedes(after, settled) ? after : settled;
		MemoryContextReset(cx);
		if ((k + 1) % 64 == 0 && FullTransactionIdPrecedes(published, FullTransactionIdPrecedes(settled, rest) ? settled : rest))
		{
			published = FullTransactionIdPrecedes(settled, rest) ? settled : rest;
			advance_frozenxid(rel, published, oldest_fx, cutoffs);
		}
	}
	if (rewrite_left == 0)
		sift_vacuum_say_deferred(elevel, rewrite_budget);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	if (window)
		pfree(window);
	pfree(order);
	return deferred || rewrite_left == 0 || sift_maint_step_spent(sift_f2_step_budget());
}

/* A VACUUM that is not aggressive leaves the rows a hot standby may still read for the grace of sift_standby_safe_horizon */
static FullTransactionId
standby_safe(Relation rel, FullTransactionId oldest_fx, bool aggressive)
{
	FullTransactionId safe = aggressive ? oldest_fx : sift_standby_safe_horizon(rel, false);

	return FullTransactionIdPrecedes(safe, oldest_fx) ? safe : oldest_fx;
}

/* A partition of sift_tbl_f2_fold_col_deltas, in cx: its parts with column deltas rewritten in the chunks of VACUUM until no chain is left; a part in object storage is not rewritten */
static void
fold_partition(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, FullTransactionId horizon, MemoryContext cx, const char *operation)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	uint64	   *gens = palloc(sizeof(uint64) * Max(np, 1));
	int			ngens = sift_col_delta_fold_gens(rel, e, parts, np, horizon, true, gens, 0);
	bool		remote = false;

	if (ngens > 0)
		compact_chunks(rel, store, e, parts, np, gens, ngens, false, horizon, &(uint64) {UINT64_MAX});
	(void) sift_col_delta_gc(rel, e->part_id, e->key_lo, horizon);
	for (int i = 0; i < np; i++)
		remote |= (parts[i].ext_flags & SIFT_PART_EXT_REMOTE) != 0;
	{
		SiftPartitionEntry fresh = sift_col_delta_fresh_entry(rel, e->part_id, e->key_lo);
		SiftPartTailView tv;

		sift_part_tail_read(rel, &fresh, &tv);
		if (tv.has_col_delta)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
							remote ? errmsg("cannot %s \"%s\" while a part in object storage has column updates", operation, RelationGetRelationName(rel)) :
							errmsg("cannot %s \"%s\" while a transaction may still read its column updates", operation, RelationGetRelationName(rel)),
							errhint(remote ? "A part leaves object storage when it expires or when the table is rewritten; sift.tier_status lists them." :
									"Retry once the transactions that updated or read the table have ended.")));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(cx);
}

void
sift_tbl_f2_fold_col_deltas(Relation rel, const char *operation)
{
	FullTransactionId horizon = cutoff_fx(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift table fold partition");
	SiftManifestRead mr;

	sift_tbl_f2_flush_all_slabs(rel);
	mr = sift_manifest_read_range(rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if ((mr.entries[i].flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			fold_partition(rel, sift_f2_store_open(rel), &mr.entries[i], horizon, cx, operation);
	}
	MemoryContextDelete(cx);
	pfree(mr.entries);
}

static bool
vacuum_reclaim_exclusive(Relation rel, bool keep_empty)
{
	if (sift_maint_standby_streams() || sift_fsm_scanned_here(rel) || !ConditionalLockRelation(rel, AccessExclusiveLock))
		return false;
	(void) sift_fsm_reclaim_exclusive(rel, keep_empty);
	UnlockRelation(rel, AccessExclusiveLock);
	return true;
}

void
sift_tbl_f2_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, relation_vacuum_visits, count));
	sift_tbl_f2_vacuum(rel, params, bstrategy, false);
}

void
sift_tbl_f2_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy, bool explicit_maintain)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, table_vacuum_visits, count));
	SiftF2Store *store = sift_f2_store_open(rel);
	struct VacuumCutoffs cutoffs;
	bool		aggressive = vacuum_get_cutoffs(rel, params, &cutoffs);
	FullTransactionId next = ReadNextFullTransactionId();
	FullTransactionId raw_oldest_fx = cutoff_fx(next, cutoffs.OldestXmin);
	FullTransactionId oldest_fx = standby_safe(rel, raw_oldest_fx, aggressive);
	FullTransactionId freeze_fx = cutoff_fx(next, cutoffs.FreezeLimit);
	FullTransactionId target_fx = aggressive ? oldest_fx : freeze_fx;
	VacCtx		vc = {.cx = CurrentMemoryContext,.rel = rel,.strategy = bstrategy};
	SiftManifestRead mr;
	FullTransactionId new_oldest;
	int			elevel = (params->options & VACOPT_VERBOSE) != 0 ? INFO : DEBUG2;
	SiftF2TableTrace trace = {0};
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	TimestampTz start = GetCurrentTimestamp();
	uint64		manifest_before = meta.manifest_version;
	const bool	failsafe = VacuumFailsafeActive || vacuum_xid_failsafe_check(&cutoffs);
	const bool	truncate = !failsafe && params->truncate == VACOPTVALUE_ENABLED && store->opts.vacuum_truncate;
	const bool	skip_indexes = failsafe || params->index_cleanup == VACOPTVALUE_DISABLED;
	const bool	keep_dead = skip_indexes && rel->rd_rel->relhasindex;
	volatile bool vac_hold = false;
	volatile bool vac_succeeded = false;

	VacuumFailsafeActive = failsafe;
	if (failsafe)
		VacuumCostActive = false;
	else if (!sift_worker_paced())
		VacuumUpdateCosts();
	const bool budget_owner = AmAutoVacuumWorkerProcess() && sift_maint_step_begin();

	sift_f2_pin_cache_off(true);
	PG_TRY();
	{
		bool		rewrite_deferred;

		vac_hold = sift_maint_rel_vacuum_begin(RelationGetRelid(rel), true);
		sift_f2_vacuum_progress_begin(rel);
		if (elevel == INFO)
			sift_f2_table_trace_begin(&trace, rel);
		if (!skip_indexes)
		{
			vac_open_indexes(rel, RowExclusiveLock, &vc.nindexes, &vc.indexes);
			vc.stats = palloc0(sizeof(IndexBulkDeleteResult *) * Max(vc.nindexes, 1));
		}
		sift_horizon_vacuum_read_begin(rel);
		PG_TRY(2);
		{
			SiftVmOrphanSeen seen = {0};
			bool		already_swept = false, index_deferred = false;

			sift_stage_flush(rel);
			mr = sift_manifest_read_range(rel, NULL, NULL);
			sift_f2_vacuum_progress_total(rel);
			vc.nblocks = RelationGetNumberOfBlocks(rel);
			for (int i = 0; i < mr.n; i++)
				vc.parts_total += (int) mr.entries[i].nparts;
			collect_all(&vc, store, &mr, oldest_fx, raw_oldest_fx, aggressive, explicit_maintain);
			sift_f2_vacuum_progress_scanned(1, 1);
			if (vc.ntids > 0 && !sift_maint_step_spent(sift_f2_step_budget()))
			{
				SiftVmOrphanPrep *prep = sift_tbl_vm_orphan_prep(rel, raw_oldest_fx, &seen);

				index_deferred = !flush_batch(&vc, prep);
				already_swept = !index_deferred && sift_tbl_vm_orphan_prep_complete(prep);
				sift_tbl_vm_orphan_prep_free(prep);
			}
			if (vc.tids != NULL)
				pfree(vc.tids);
			sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_VACUUM_HEAP);
			if (aggressive)
				sift_tbl_rowlock_clear_lockers(rel);
			cutoffs.OldestMxact = sift_tbl_rowlock_vacuum_mxid(rel, cutoffs.OldestMxact);
			if (truncate)
				(void) vacuum_reclaim_exclusive(rel, true);
			rewrite_deferred = settle_all(rel, store, &mr, &cutoffs, oldest_fx, raw_oldest_fx, target_fx, aggressive, keep_dead, vc.nblocks, elevel, explicit_maintain);
			sift_f2_tier_maintain(rel, store, oldest_fx, keep_dead);
			rewrite_deferred |= index_deferred || !sift_tbl_vm_vacuum_opts(rel, raw_oldest_fx, freeze_fx, vc.indexes, vc.nindexes, vc.stats, bstrategy, already_swept, seen, skip_indexes);
			sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_INDEX_CLEANUP);
			sift_f2_vacuum_progress_indexes(vc.nindexes, 0);
			for (int i = 0; i < vc.nindexes; i++)
			{
				IndexVacuumInfo ivinfo = {.index = vc.indexes[i],.heaprel = rel,.estimated_count = true,.message_level = DEBUG2,.strategy = bstrategy,
				.num_heap_tuples = (double) (sift_col_meta_read(rel).total_rows)};

				vc.stats[i] = index_vacuum_cleanup(&ivinfo, vc.stats[i]);
				sift_f2_vacuum_progress_indexes(vc.nindexes, i + 1);
			}
			if (!skip_indexes)
				vac_close_indexes(vc.nindexes, vc.indexes, NoLock);
			if (store->nscopes > 0)
				(void) sift_f2_scope_refresh(rel);
			sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_FINAL_CLEANUP);
			new_oldest = recompute_oldest(rel, oldest_fx);
			store_oldest_active(rel, new_oldest, oldest_fx);
			update_relstats(rel, new_oldest, &cutoffs);
		}
		PG_FINALLY(2);
		{
			sift_horizon_vacuum_read_end(rel);
		}
		PG_END_TRY(2);
		sift_f2s_bridge_prune(rel);
		sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_TRUNCATE);
		if (!(truncate && sift_fsm_stats_fast(rel).quarantine_blocks > 0 && vacuum_reclaim_exclusive(rel, false)))
			(void) sift_fsm_reclaim(rel);
		if (truncate && !sift_maint_step_spent(sift_f2_step_budget()))
		{
			sift_colz_thread_fini();
			sift_mem_trim_os();
			(void) sift_f2_tail_relocate_ex(rel, sift_f2_store_open(rel), oldest_fx, PG_INT64_MIN, false, keep_dead);
			(void) sift_fsm_tail_shrink(rel, false);
		}
		vac_succeeded = !skip_indexes && !rewrite_deferred && !sift_maint_step_spent(sift_f2_step_budget());
		meta = sift_col_meta_read(rel);
		if (vc.total_dead > 0 || meta.manifest_version != manifest_before)
			sift_col_meta_note_ok(rel, SIFT_JOB_VACUUM, start, false);
		sift_f2_say_table_vacuum(&trace, rel, elevel, vc.total_dead, vc.batches, (double) (meta.total_rows - meta.total_dead), (double) meta.total_dead);
		sift_f2_vacuum_progress_end();
		sift_f2_pace_pay();
	}
	PG_FINALLY();
	{
		sift_f2_pin_cache_off(false);
		if (vac_hold)
			sift_maint_rel_vacuum_end(RelationGetRelid(rel), vac_succeeded, false);
		if (budget_owner)
		{
			sift_maint_step_end();
			sift_f2_pace_reset();
		}
	}
	PG_END_TRY();
	sift_derived_request_for_base(rel);
	sift_mem_trim_os();
}
