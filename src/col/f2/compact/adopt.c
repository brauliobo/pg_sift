/*
 * col/f2/compact/adopt.c - the deletes a compaction adopts (adopt.h).
 */
#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/compact/adopt.h"
#include "col/f2/del/delete.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING
void
sift_compact_test_delete_meanwhile(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec)
{
	MemoryContext icx;
	SiftPart   *part = sift_compact_open_input(rel, d, (uint32) part_id, &icx);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	uint64	   *tids = sift_part_read_tids(rel, part, dir, 0);
	int			n = Min(sift_test_compact_delete, dir[0].nrows);
	SiftPendDelRec *recs = palloc(Max(n, 1) * sizeof(SiftPendDelRec));

	MemoryContextDelete(icx);
	for (int i = 0; i < n; i++)
		recs[i] = (SiftPendDelRec) {.tid = tids[i],.xmax = InvalidTransactionId,.cmax = 0};
	sift_test_compact_delete = 0;
	(void) sift_del_bulk(rel, part_id, key_lo, recs, n, false, spec);
}
#endif

void
sift_compact_deletes_reserve(SiftCompactDeletes *del, int64 more)
{
	Size		bytes;

	if (more == 0)
		return;
	if (more > SIFT_COMPACT_ADOPT_MAX - del->n)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a compaction adopts at most %d deletes that reached its inputs", SIFT_COMPACT_ADOPT_MAX),
						errhint("Run VACUUM again once the deletes settle.")));
	bytes = ((Size) del->n + more) * sizeof(SiftPendDelRec);
	del->recs = del->recs ? repalloc_extended(del->recs, bytes, MCXT_ALLOC_HUGE) : palloc_extended(bytes, MCXT_ALLOC_HUGE);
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
	SiftDv	   *base;

	a.grows = MemoryContextAlloc(bag, Max(a.ngranules, 1) * sizeof(uint16));
	for (uint32 g = 0; g < a.ngranules; g++)
		a.grows[g] = dir[g].nrows;
	base = out->dv_blk != InvalidBlockNumber ? sift_dv_read(rel, out, (uint32) part_id, a.grows) : NULL;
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
		SiftDv	   *base;

		if (a->nmarks == 0)
			continue;
		base = out[k].dv_blk != InvalidBlockNumber ? sift_dv_read(rel, &out[k], (uint32) part_id, a->grows) : NULL;
		sift_compact_release_outputs_dv(rel, &out[k]);
		(void) sift_dv_write(rel, sift_dv_merge(base, a->marks, a->nmarks, out[k].part_gen, sift_manifest_new_gen(rel, 1), a->ngranules, a->grows), (uint32) part_id, &out[k]);
		MemoryContextReset(scratch);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(bag);
	return !ambiguous;
}
