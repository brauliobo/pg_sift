/*
 * col/f2/compact/adopt.c - the deletes a compaction adopts (adopt.h).
 */
#include "core/host.h"

#include "access/xact.h"
#include "miscadmin.h"
#include "utils/resowner.h"

#include "col/f2/compact/adopt.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "core/limits.h"
#include "core/memtrack.h"

/* A row an input holds dead now that the outputs hold alive: its deleter had not committed when the compaction read the input (a join carries the committed ones), nor aborted */
static bool
dead_meanwhile(const DeadBits committed, const SiftDvGran *dg, int k, SiftXidHorizonCache *hc)
{
	TransactionId x = dg->xmax ? dg->xmax[k].xmax : InvalidTransactionId;

	CHECK_FOR_INTERRUPTS();
	return !sift_compact_bits_dead(committed, dg->granule_id, dg->rows[k]) &&
		!(TransactionIdIsNormal(x) && sift_xid_horizon_status(hc, x) == SIFT_H_ABORTED);
}

void
sift_compact_collect_meanwhile(Relation rel, uint32 part_id, const SiftPartDesc *d, const DeadBits committed, const SiftDv *now, void *fold, SiftCompactDeletes *del)
{
	MemoryContext icx = NULL;
	SiftPart   *part = NULL;
	SiftGranuleDesc *dir = NULL;
	SiftXidHorizonCache hc;
	int64		n = 0;

	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	for (int i = 0; i < now->ndirty; i++)
		for (int k = 0; k < now->gran[i].ndead; k++)
			n += dead_meanwhile(committed, &now->gran[i], k, &hc);
	sift_compact_deletes_reserve(del, n);
	for (int i = 0; i < now->ndirty; i++)
	{
		const SiftDvGran *dg = &now->gran[i];
		uint64	   *tids = NULL;

		for (int k = 0; k < dg->ndead; k++)
		{
			if (!dead_meanwhile(committed, dg, k, &hc))
				continue;
			if (part == NULL)
			{
				part = sift_compact_open_input(rel, d, part_id, &icx);
				dir = sift_part_granule_dir(rel, part);
			}
			if (tids == NULL)
			{
				tids = sift_part_read_tids(rel, part, dir, dg->granule_id);
				if (fold != NULL)
					sift_compact_fold->row_tids(fold, d->part_gen, dg->granule_id, tids, dir[dg->granule_id].nrows);
			}
			del->recs[del->n++] = (SiftPendDelRec) {.tid = tids[dg->rows[k]],.xmax = dg->xmax ? dg->xmax[k].xmax : InvalidTransactionId,.cmax = dg->xmax ? dg->xmax[k].cmax : 0};
		}
		if (tids != NULL)
			pfree(tids);
	}
	if (icx != NULL)
		MemoryContextDelete(icx);
}

#ifdef SIFT_TESTING
static void
delete_first(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec, int count, TransactionId xmax)
{
	MemoryContext icx;
	SiftPart   *part = sift_compact_open_input(rel, d, (uint32) part_id, &icx);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	uint64	   *tids = sift_part_read_tids(rel, part, dir, 0);
	int			n = Min(count, dir[0].nrows);
	SiftPendDelRec *recs = palloc(Max(n, 1) * sizeof(SiftPendDelRec));

	MemoryContextDelete(icx);
	for (int i = 0; i < n; i++)
		recs[i] = (SiftPendDelRec) {.tid = tids[i],.xmax = xmax,.cmax = 0};
	(void) sift_del_bulk(rel, part_id, key_lo, recs, n, false, spec);
}

bool		sift_test_compact_delete_xid = false;

void
sift_compact_test_delete_meanwhile(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec)
{
	int			n = sift_test_compact_delete;

	sift_test_compact_delete = 0;
	delete_first(rel, part_id, key_lo, d, spec, n, sift_test_compact_delete_xid ? GetCurrentTransactionId() : InvalidTransactionId);
}

void
sift_compact_test_delete_aborted(Relation rel, uint64 part_id, const uint8 *key_lo, uint64 gen, const SiftPartSpec *spec, int n)
{
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner owner = CurrentResourceOwner;
	SiftPartitionEntry e;
	SiftPartDesc *parts;
	int			nparts,
				at = 0;

	if (!sift_manifest_find_entry(rel, part_id, key_lo, &e))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift test: partition %llu is not in the manifest", (unsigned long long) part_id)));	/* check-errors: allow */
	parts = sift_manifest_read_parts(rel, &e, &nparts);
	while (at < nparts - 1 && parts[at].part_gen != gen)
		at++;
	BeginInternalSubTransaction(NULL);
	delete_first(rel, part_id, key_lo, &parts[at], spec, n, GetCurrentTransactionId());
	RollbackAndReleaseCurrentSubTransaction();
	MemoryContextSwitchTo(cx);
	CurrentResourceOwner = owner;
}
#endif

void
sift_compact_deletes_reserve(SiftCompactDeletes *del, int64 more)
{
	Size		bytes;

	const int	max_adopt = (int) sift_limit(compact_adopt_max, SIFT_COMPACT_ADOPT_MAX);

	if (more == 0)
		return;
	if (more > max_adopt - del->n)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a compaction adopts at most %d deletes that reached its inputs", max_adopt),
						errhint("Run VACUUM again once the deletes settle.")));
	bytes = ((Size) del->n + more) * sizeof(SiftPendDelRec);
	del->recs = del->recs ? repalloc_extended(del->recs, bytes, MCXT_ALLOC_HUGE) : palloc_extended(bytes, MCXT_ALLOC_HUGE);
}

static uint64 *
read_input_tids(Relation rel, uint64 part_id, const SiftPartDesc *d, uint32 gid, uint16 nrows,
				SiftPart **part, SiftGranuleDesc **dir, MemoryContext *icx,
				void (*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n),
				void *fold)
{
	uint64	   *tids;

	if (*part == NULL)
	{
		*part = sift_compact_open_input(rel, d, (uint32) part_id, icx);
		*dir = sift_part_granule_dir(rel, *part);
	}
	tids = sift_part_read_tids(rel, *part, *dir, gid);
	if (row_tids != NULL)
		row_tids(fold, d->part_gen, gid, tids, nrows);
	return tids;
}

static inline bool
unsettled_entry_keep(const DeadBits all, const DeadBits settled, uint32 gid, const SiftDvGran *g, int k, SiftXidHorizonCache *hc, TransactionId *xout)
{
	TransactionId x = g->xmax ? g->xmax[k].xmax : InvalidTransactionId;

	if (!sift_compact_bits_dead(all, gid, g->rows[k]) ||
		sift_compact_bits_dead(settled, gid, g->rows[k]) ||
		!TransactionIdIsValid(x) ||
		sift_xid_horizon_status(hc, x) == SIFT_H_ABORTED)
		return false;
	*xout = x;
	return true;
}

void
sift_compact_collect_settled_dead(Relation rel, uint64 part_id, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows,
								  uint64 *const *settled, void (*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n),
								  void *fold, SiftCompactDeletes *del)
{
	MemoryContext icx = NULL;
	SiftPart   *part = NULL;
	SiftGranuleDesc *dir = NULL;

	if (settled == NULL)
		return;
	for (uint32 g = 0; g < ngranules; g++)
	{
		uint64	   *bits = settled[g];
		int64		cnt = 0;
		uint64	   *tids;

		if (bits == NULL)
			continue;
		for (uint16 r = 0; r < grows[g]; r++)
			cnt += (bits[r >> 6] >> (r & 63)) & 1;
		if (cnt == 0)
			continue;
		tids = read_input_tids(rel, part_id, d, g, grows[g], &part, &dir, &icx, row_tids, fold);
		sift_compact_deletes_reserve(del, cnt);
		for (uint16 r = 0; r < grows[g]; r++)
			if ((bits[r >> 6] >> (r & 63)) & 1)
				del->recs[del->n++] = (SiftPendDelRec) {.tid = tids[r],.xmax = InvalidTransactionId,.cmax = 0};
		pfree(tids);
	}
	if (icx != NULL)
		MemoryContextDelete(icx);
}

void
sift_compact_collect_unsettled_dead(Relation rel, uint64 part_id, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows,
									const DeadBits all, const DeadBits settled, SiftXidHorizonCache *hc,
									void (*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n),
									void *fold, SiftCompactDeletes *del)
{
	MemoryContext caller_cx = CurrentMemoryContext;
	MemoryContext walk_cx;
	MemoryContext icx = NULL;
	SiftPart   *part = NULL;
	SiftGranuleDesc *dir = NULL;
	SiftDvWalk	w;
	SiftDvGran	g;

	if (d->dv_blk == InvalidBlockNumber || all == NULL)
		return;
	walk_cx = sift_mem_allocset_create(caller_cx, "sift compact unsettled dv");
	MemoryContextSwitchTo(walk_cx);
	sift_dv_walk_begin(&w, rel, d, grows);
	while (sift_dv_walk_next(&w, &g))
	{
		uint32		gid = g.granule_id;
		int64		cnt = 0;
		TransactionId x;

		if (gid < ngranules && all[gid] != NULL)
			for (int k = 0; k < g.ndead; k++)
			{
				CHECK_FOR_INTERRUPTS();
				cnt += unsettled_entry_keep(all, settled, gid, &g, k, hc, &x);
			}
		if (cnt > 0)
		{
			uint64	   *tids;

			MemoryContextSwitchTo(caller_cx);
			tids = read_input_tids(rel, part_id, d, gid, grows[gid], &part, &dir, &icx, row_tids, fold);
			sift_compact_deletes_reserve(del, cnt);
			for (int k = 0; k < g.ndead; k++)
				if (unsettled_entry_keep(all, settled, gid, &g, k, hc, &x))
					del->recs[del->n++] = (SiftPendDelRec) {.tid = tids[g.rows[k]],.xmax = x,.cmax = g.xmax[k].cmax};
			pfree(tids);
			MemoryContextSwitchTo(walk_cx);
		}
		sift_dv_gran_free(&g);
	}
	sift_dv_walk_end(&w);
	MemoryContextSwitchTo(caller_cx);
	sift_mem_delete_release(walk_cx);
	if (icx != NULL)
		MemoryContextDelete(icx);
}

typedef struct Adoption
{
	SiftDvMark *marks;
	uint16	   *grows;
	uint32		ngranules;
	int			nmarks;
} Adoption;

static Adoption
locate_deletes(Relation rel, uint64 part_id, const SiftPendDelRec *recs, int n, const SiftPartDesc *out, bool *done, MemoryContext bag)
{
	SiftPart   *part = sift_part_open_desc(rel, out, (uint32) part_id);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	Adoption	a = {.ngranules = part->hdr.ngranules};
	SiftDvImage *base;
	bool		unaborted;

	a.grows = MemoryContextAlloc(bag, Max(a.ngranules, 1) * sizeof(uint16));
	for (uint32 g = 0; g < a.ngranules; g++)
		a.grows[g] = dir[g].nrows;
	base = out->dv_blk != InvalidBlockNumber ? sift_dv_image_read(rel, out, a.grows, &unaborted) : NULL;
	a.nmarks = sift_del_locate(rel, part, dir, recs, n, done, &a.marks, base, NULL);
	if (a.nmarks > 0)
	{
		Size		bytes = a.nmarks * sizeof(SiftDvMark);

		a.marks = memcpy(MemoryContextAllocExtended(bag, bytes, MCXT_ALLOC_HUGE), a.marks, bytes);
	}
	else
	{
		pfree(a.grows);
		a.grows = NULL;
	}
	return a;
}

bool
sift_compact_adopt_deletes(Relation rel, uint64 part_id, const SiftCompactDeletes *del, SiftPartDesc *out, int nout)
{
	MemoryContext bag = sift_mem_allocset_create(CurrentMemoryContext, "sift compact adoption marks");
	MemoryContext scratch = sift_mem_allocset_create(bag, "sift compact adopt");
	MemoryContext old = MemoryContextSwitchTo(bag);
	const Size	n = del->n;
	SiftPendDelRec *twice = palloc_extended(2 * n * sizeof(SiftPendDelRec), MCXT_ALLOC_HUGE);
	bool	   *done = palloc_extended(2 * n * sizeof(bool), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	Adoption   *marks = palloc(nout * sizeof(Adoption));
	bool		ambiguous = false;

	memcpy(twice, del->recs, n * sizeof(SiftPendDelRec));
	memcpy(twice + n, del->recs, n * sizeof(SiftPendDelRec));
	MemoryContextSwitchTo(scratch);
	for (int k = 0; k < nout; k++)
	{
		CHECK_FOR_INTERRUPTS();
		marks[k] = locate_deletes(rel, part_id, twice, 2 * del->n, &out[k], done, bag);
		MemoryContextReset(scratch);
	}
	for (Size i = n; i < 2 * n && !ambiguous; i++)
		ambiguous = done[i];
	for (int k = 0; !ambiguous && k < nout; k++)
	{
		Adoption   *a = &marks[k];
		SiftDvImage *base;
		SiftDvStream stream;
		SiftPartDesc original = out[k], replacement = original;
		SiftPartDesc *outk = &replacement;
		bool		unaborted;

		if (a->nmarks == 0)
			continue;
		base = original.dv_blk != InvalidBlockNumber ? sift_dv_image_read(rel, &original, a->grows, &unaborted) : NULL;
		stream.dv_gen = sift_manifest_new_gen(rel, 1);
		stream.bytes = sift_dv_image_merge(base, a->marks, a->nmarks, original.part_gen, stream.dv_gen, a->ngranules, a->grows, &stream.len);
		sift_dv_write_streams(rel, (uint32) part_id, &stream, &outk, 1, NULL);
		out[k] = replacement;
		sift_compact_release_outputs_dv(rel, &original);
		MemoryContextReset(scratch);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(bag);
	return !ambiguous;
}
