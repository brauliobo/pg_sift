/*
 * col/f1_engine/store_ops_unnest_par.c - the aggregate scan of a LATERAL unnest of a Format 1 index (store_ops_unnest.c) in the participants of a parallel run (agg/par/par.h): the leader lists the
 * superblocks of the directory view it exported, every participant runs the statement as the serial run does over the superblocks it claims, into the groups of its own state.
 */
#include "col/f1_engine/store_ops_unnest.h"

typedef struct F1UnPar
{
	UnRun		u;
	Relation	heap;
	Relation	index;
	Snapshot	snap;
	const void *view;
	MemoryContext cx;
	MemoryContext morsel_cx;	/* the source of a run of superblocks */
} F1UnPar;

static struct SiftAggScan *
par_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats,
		  struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 unnest parallel scan");
	MemoryContext old = MemoryContextSwitchTo(cx);
	F1UnPar    *p = sift_palloc0_aligned(F1UnPar, 1);

	SIFT_INVARIANT(index != NULL, "a parallel unnest reads a sift_col index");
	*p = (F1UnPar) {.heap = heap,.index = index,.snap = snap,.cx = cx,.morsel_cx = sift_mem_allocset_create(cx, "sift f1 unnest parallel morsel")};
	sift_f1_unnest_open(&p->u, spec, NULL, heap, index, stats, star);
	p->u.star = NULL;
	MemoryContextSwitchTo(old);
	return (struct SiftAggScan *) p;
}

static void
par_plan(struct SiftAggScan *scan, const struct SiftScopeRouter *router, SiftParPlan *out)
{
	F1UnPar    *p = (F1UnPar *) scan;

	sift_f1_par_plan(p->heap, p->index, p->snap, p->cx, out);
}

static void
par_morsel_begin(struct SiftAggScan *scan, const uint64 *view, uint32 nview)
{
	((F1UnPar *) scan)->view = nview > 0 ? view : NULL;
}

static void
par_morsel(struct SiftAggScan *scan, SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n)
{
	F1UnPar    *p = (F1UnPar *) scan;
	const SiftF1Range range = {.view = p->view,.sb_lo = first,.sb_hi = first + n};
	MemoryContext old = MemoryContextSwitchTo(p->morsel_cx);

	p->u.pipe->group = into;
	sift_f1_unnest_read(&p->u, p->heap, p->index, NULL, 0, p->snap, &range);
	MemoryContextSwitchTo(old);
	MemoryContextReset(p->morsel_cx);
}

static void
par_end(struct SiftAggScan *scan)
{
	F1UnPar    *p = (F1UnPar *) scan;

	sift_f1_unnest_close(&p->u);
	MemoryContextDelete(p->cx);
}

const SiftStoreParOps sift_f1_unnest_par_ops = {
	.begin = par_begin,
	.plan = par_plan,
	.morsel_begin = par_morsel_begin,
	.morsel = par_morsel,
	.end = par_end
};
