/*
 * col/f2/compact/outputs.c - the output parts of a compaction: the slack of their cubes, and the parts given back (compact.h).
 */
#include "core/host.h"

#include "storage/lmgr.h"

#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/idx.h"
#include "col/f2/preagg/v2.h"
#include "core/cmp.h"
#include "core/part_lock.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/sift.h"

/* One row is about 28 bytes. Keep a batch inside the maintenance budget so a merge does not follow the table. */
int
sift_compact_output_row_cap(const SiftMemTracker *mem)
{
	Size		budget = mem != NULL ? mem->budget : sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	int			by_batch = (int) Min((Size) INT_MAX, Max(budget / 64, (Size) 1024));

	return Min(sift_rowbuf_row_cap(), by_batch);
}

/* An input has its own context, which the caller deletes after its last use. */
SiftPart *
sift_compact_open_input(Relation rel, const SiftPartDesc *d, uint32 part_id, MemoryContext *cx)
{
	MemoryContext old;
	SiftPart   *part;

	*cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact input");
	old = MemoryContextSwitchTo(*cx);
	part = sift_part_open(rel, d->header_blk, d->part_gen, part_id);
	MemoryContextSwitchTo(old);
	part->io_mode = SIFT_IOS_MAINT_SEQ;
	return part;
}

/* The blocks of a part, added to those a commit releases: its deletion vector is not among them, the commit releases the one the manifest holds when it is made */
void
sift_compact_release_part(const SiftPart *part, SiftExtent **rel_ext, int *nrel)
{
	int			nb;
	SiftExtent *blocks = sift_part_blocks(part, &nb);

	sift_ext_append(rel_ext, nrel, blocks, nb);
}

static uint64
live_rows(const SiftPartDesc *d)
{
	return d->nrows - Min(d->ndead, d->nrows);
}

uint64
sift_compact_preagg_slack(const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens)
{
	uint64		mine = 0,
				all = 0;

	for (int i = 0; i < nparts; i++)
	{
		all += live_rows(&parts[i]);
		for (int k = 0; k < ngens; k++)
			mine += parts[i].part_gen == gens[k] ? live_rows(&parts[i]) : 0;
	}
	return all == 0 ? SIFT_PAG_BUDGET_SLACK : SIFT_PAG_BUDGET_SLACK * mine / all;
}

void
sift_compact_release_outputs_dv(Relation rel, const SiftPartDesc *out)
{
	sift_dv_release(rel, out);
}

void
sift_compact_release_outputs(Relation rel, uint64 part_id, SiftPartDesc *out, int nout)
{
	for (int k = 0; k < nout; k++)
	{
		SiftPartDesc d = out[k];
		int			nb;
		SiftExtent *blocks;

		if (d.header_blk == InvalidBlockNumber)
			continue;
		out[k].header_blk = InvalidBlockNumber;
		out[k].dv_blk = InvalidBlockNumber;
		blocks = sift_part_blocks(sift_part_open(rel, d.header_blk, d.part_gen, (uint32) part_id), &nb);
		sift_fsm_release(rel, blocks, nb, InvalidFullTransactionId);
		sift_compact_release_outputs_dv(rel, &d);
	}
}

void
sift_compact_release_outputs_quiet(Relation rel, uint64 part_id, SiftPartDesc *out, int nout)
{
	if (out == NULL || nout <= 0)
		return;
	SIFT_PG_TRY_QUIET();
	{
		sift_compact_release_outputs(rel, part_id, out, nout);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
}

bool
sift_compact_abandon(Relation rel, uint64 part_id, SiftPartDesc *out, int nout, bool packed, void *fold)
{
	if (fold != NULL)
		sift_compact_fold->forget(fold);
	sift_compact_release_outputs(rel, part_id, out, nout);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	if (packed)
		UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
	return false;
}

void
sift_compact_join_outputs(Relation rel, uint64 part_id, SiftPartDesc *out, const int *slots, int n, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold,
						  FullTransactionId horizon, SiftCompactResult *res)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift compact output join");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPartDesc **at = palloc(n * sizeof(*at));
	SiftExtent *given = palloc(sizeof(SiftExtent));
	SiftCompactResult result = {0};
	SiftPartDesc joined;
	int ngiven = 0;
	bool done;

	for (int i = 0; i < n; i++)
		at[i] = &out[slots[i]];
	done = sift_compact_join_parts(rel, part_id, at, n, spec, cut, bounds_hold, horizon, &given, &ngiven, &result, &joined);
	if (!done && n > 2)
	{
		ngiven = 0;
		result = (SiftCompactResult) {0};
		done = sift_compact_join_parts(rel, part_id, at, n - 1, spec, cut, bounds_hold, horizon, &given, &ngiven, &result, &joined);
		if (done)
			n--;
	}
	if (done)
		sift_fsm_release(rel, given, ngiven, InvalidFullTransactionId);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(scratch);
	if (done)
	{
		res->bytes_out += joined.nbytes;
		res->granules_written += result.granules_written;
		out[slots[0]] = joined;
		for (int i = 1; i < n; i++)
		{
			out[slots[i]].nrows = 0;
			out[slots[i]].header_blk = InvalidBlockNumber;
		}
	}
}

void
sift_compact_drop_dead_outputs(SiftPartDesc *out, int *nout, int from, SiftEpochSink *es)
{
	int			n = *nout;
	int			live = from;
	int		   *map = es->nbuckets > 1 ? palloc((Size) (n - from) * sizeof(int)) : NULL;

	for (int i = from; i < n; i++)
	{
		if (out[i].nrows == 0)
			continue;
		if (map != NULL)
			map[i - from] = live;
		if (live != i)
			out[live] = out[i];
		live++;
	}
	if (map != NULL)
	{
		for (int k = 0; k < es->nbuckets; k++)
		{
			SiftEpochSinkSlot *ok = &es->items[k];

			for (int j = 0; j < ok->join_count; j++)
				if (ok->join_slots[j] >= from)
					ok->join_slots[j] = map[ok->join_slots[j] - from];
		}
		pfree(map);
	}
	*nout = live;
}

static int
ref_by_gen(const void *a, const void *b)
{
	uint64		x = ((const SiftPartRef *) a)->part_gen,
				y = ((const SiftPartRef *) b)->part_gen;

	return x < y ? -1 : x > y;
}

int
sift_compact_release_packed_pages(Relation rel, uint64 part_id, const char *base, Size stride, int ngens, SiftExtent *out)
{
	SiftPartRef *leaving = palloc(Max(ngens, 1) * sizeof(SiftPartRef));
	BlockNumber *pages = palloc(Max(ngens, 1) * sizeof(BlockNumber));
	int			nleaving = 0,
				npages = 0,
				n = 0;
	SiftLivePackedSet live;

	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *d = (const SiftPartDesc *) (base + (Size) i * stride);

		if (d->flags & SIFT_PART_FLAG_PACKED_SLOT)
		{
			leaving[nleaving++] = (SiftPartRef) {(uint32) part_id, d->part_gen};
			pages[npages++] = d->header_blk;
		}
	}
	if (npages > 0)
	{
		qsort(leaving, nleaving, sizeof(SiftPartRef), ref_by_gen);
		sift_sort_u32(pages, npages);
		sift_live_packed_set_build(rel, &live);
		for (int i = 0; i < npages; i++)
			if ((i == 0 || pages[i] != pages[i - 1]) && sift_packed_unreferenced_in(rel, pages[i], leaving, nleaving, &live))
				out[n++] = (SiftExtent) {pages[i], 1};
		sift_live_packed_set_free(&live);
	}
	pfree(pages);
	pfree(leaving);
	return n;
}
