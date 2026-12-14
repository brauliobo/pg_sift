#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/batch.h"
#include "col/f2/f2.h"
#include "col/f2/part/vis.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/vacuum/run.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "table/f2/vac_runs.h"

#define SIFT_VAC_ROW_BYTES 64
#define SIFT_VAC_EXPANSION 8

bool
sift_vac_needs_compaction(const SiftPartDesc *d, FullTransactionId target, double dead_scale, bool keep_dead)
{
	if (d->ext_flags & SIFT_PART_EXT_REMOTE)
		return false;
	/* STOR[STOR-TBL-04]: dead-part compaction gate (relopt dead_rewrite_pct + 0-WAL drop when ndead==nrows) */
	return d->level == 0 || (!keep_dead && sift_compact_dead_due(d->ndead, d->nrows, dead_scale)) ||
		((d->flags & SIFT_PART_FLAG_UNFROZEN) != 0 && FullTransactionIdPrecedes(d->min_xid, target));
}

/* What a part takes in the buffer of the compaction that rewrites it */
uint64
sift_vac_part_mem(const SiftPartDesc *d)
{
	return Max((uint64) d->nrows * SIFT_VAC_ROW_BYTES, d->nbytes * SIFT_VAC_EXPANSION);
}

static void
stage_window(SiftCompactBatch *b, SiftSpool *group, uint64 bytes, int n, uint64 *left)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, stage_window_visits, count));
	sift_spool_rewind(group);
	if (*left && sift_f2_vac_can_rewrite(bytes, n))
	{
		uint64		written = sift_f2_vac_stage_chunk(b, group, n);

		*left -= Min(*left, written);
	}
	else
		for (int j = 0; j < n; j++)
		{
			SiftPartDesc d;

			sift_spool_read(group, &d, sizeof(d));
			sift_manifest_batch_put(b->list, &d);
		}
	sift_spool_close(group);
}

static void
stage_chunks(SiftCompactBatch *b, SiftSpool *ordered, SiftSpoolPool *pool, uint64 *left)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, stage_chunks_visits, count));
	const uint64 budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
	const uint64 output_budget = sift_f2_vac_output_budget();
	SiftSpool  *group = sift_spool_pool(pool);
	uint64		bytes = 0, mem = 0;
	int			n = 0;

	for (uint64 at = 0; at < sift_spool_len(ordered); at += sizeof(SiftVacItem))
	{
		SiftVacItem item;

		CHECK_FOR_INTERRUPTS();
		sift_spool_read(ordered, &item, sizeof(item));
		if (n && item.gen == item.part.part_gen &&
			(bytes + item.part.nbytes > output_budget || mem + sift_vac_part_mem(&item.part) > budget))
		{
			stage_window(b, group, bytes, n, left);
			group = sift_spool_pool(pool);
			n = 0;
			bytes = mem = 0;
		}
		sift_spool_write(group, &item.part, sizeof(item.part));
		n++;
		mem += sift_vac_part_mem(&item.part);
		bytes += item.part.nbytes;
	}
	stage_window(b, group, bytes, n, left);
}

static bool
vac_classify_parts(Relation rel, const SiftPartitionEntry *e, FullTransactionId target, double dead_scale, SiftVacRuns *runs, SiftSpool *keep)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_classify_parts_visits, count));
	SiftSourceCursor cursor;
	SiftSourcePage page;
	uint32		peak = 0;

	sift_source_begin(&cursor, e);
	while (sift_source_next(rel, e, &cursor, &page))
	{
		uint32		n = 0;

		peak = Max(peak, page.n);
		for (uint32 i = 0; i < page.n; i++)
		{
			const SiftPartDesc *d = &page.parts[i];

			if (d->flags & SIFT_PART_FLAG_PACKED_SLOT)
			{
				sift_source_close(&cursor);
				return false;
			}
			if (sift_vac_needs_compaction(d, target, dead_scale, false))
				page.parts[n++] = *d;
			else
			{
				runs->maintenance |= d->level == SIFT_MAX_PART_LEVEL || (d->flags & SIFT_PART_FLAG_UNFROZEN) || d->dv_blk != InvalidBlockNumber;
				sift_spool_write(keep, d, sizeof(*d));
			}
		}
		page.n = n;
		sift_vac_runs_add(runs, &page);
	}
	elog(DEBUG1, "sift vacuum classification: parts=%u window=%u pages=%llu replay=%llu runs=%u",
		 cursor.ordinal, peak, (unsigned long long) cursor.chain.steps, (unsigned long long) (cursor.reads - cursor.chain.steps), runs->runs);
	return true;
}

static void
keep_parts(SiftCompactBatch *b, SiftSpool *keep, FullTransactionId raw_oldest)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, keep_parts_visits, count));
	SiftXidHorizonCache hc;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vacuum survivor");
	MemoryContext old = MemoryContextSwitchTo(cx);

	sift_xid_horizon_init(&hc, raw_oldest);
	sift_spool_rewind(keep);
	for (uint64 at = 0; at < sift_spool_len(keep); at += sizeof(SiftPartDesc))
	{
		SiftPartDesc d;
		SiftExtent *release = NULL;
		int			nrelease = 0;

		CHECK_FOR_INTERRUPTS();
		sift_spool_read(keep, &d, sizeof(d));
		if (d.dv_blk != InvalidBlockNumber)
		{
			SiftPartDesc cur = d;
			uint32		len = sift_dv_refresh_desc(b->rel, &cur);

			if (sift_dv_settle_due(&cur, b->horizon))
			{
				sift_manifest_batch_expect(b->list, &d, len);
				sift_dv_settle_part(b->rel, b->entry->part_id, &cur, b->horizon, &release, &nrelease);
				d = cur;
				d.header_blk = InvalidBlockNumber;
				sift_spool_write(b->outputs, &d, sizeof(d));
				sift_manifest_batch_retire(b->list, release, nrelease);
				d = cur;
				b->changed = true;
			}
		}
		if (sift_part_try_seal(b->rel, b->entry->part_id, &d, &hc))
			b->changed = true;
		b->plan_rewrites |= d.level == SIFT_MAX_PART_LEVEL || (d.flags & SIFT_PART_FLAG_UNFROZEN);
		sift_manifest_batch_put(b->list, &d);
		MemoryContextReset(cx);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

bool
sift_vac_stage(Relation rel, SiftF2Store *store, const SiftPartitionEntry *cand, FullTransactionId oldest,
			   FullTransactionId raw_oldest, FullTransactionId target, uint64 *left, bool *plan, bool *deferred)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_stage_visits, count));
	SiftSpoolPool pool = {.budget = Min(112 * 1024, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 8)};
	SiftVacRuns runs = {.pool = &pool};
	SiftPartitionEntry entry;
	SiftCompactBatch *b;
	SiftSpool  *keep, *ordered;
	uint64		version;
	double		dead_scale = sift_f2_compact_policy(rel).dead_scale;
	uint64		remaining = *left;
	MemoryContext old = CurrentMemoryContext;

	if (!sift_manifest_find_entry_ver(rel, cand->part_id, cand->key_lo, &entry, &version) || !entry.nparts)
		return true;
	if ((entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) || sift_f2s_lineage_has_consumers(rel) ||
		(entry.total_dead > 0 && sift_f2s_bridge_needed(rel)))
		return false;
	keep = sift_spool_pool(&pool);
	bool		compatible = vac_classify_parts(rel, &entry, target, dead_scale, &runs, keep);

	if (!compatible || !runs.runs)
	{
		sift_spool_close(keep);
		for (int j = 0; j < 2; j++)
			if (runs.file[j])
				sift_spool_close(runs.file[j]);
		return compatible && !runs.maintenance;
	}

	b = palloc_object(SiftCompactBatch);
	*b = (SiftCompactBatch) {.rel = rel,.entry = &entry,.spec = &store->spec,.cut = sift_f2_store_cut(store),.horizon = oldest};
	sift_compact_batch_begin(b, version);
	PG_TRY();
	{
		keep_parts(b, keep, raw_oldest);
		sift_spool_close(keep);
		ordered = sift_vac_runs_finish(&runs);
		stage_chunks(b, ordered, &pool, &remaining);
		sift_spool_close(ordered);
		elog(DEBUG1, "sift vacuum rewrites: allowance=%llu written=%llu", (unsigned long long) *left, (unsigned long long) (*left - remaining));
		if (sift_compact_batch_publish(b))
		{
			*left = remaining;
			*plan = b->plan_rewrites;
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		HOLD_INTERRUPTS();
		sift_compact_batch_end(b);
		RESUME_INTERRUPTS();
	}
	PG_END_TRY();
	if (!b->committed)
	{
		if (b->changed && sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &entry) &&
			(entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA))
			return false;
		*deferred = true;
	}
	return true;
}
