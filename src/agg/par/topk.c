/*
 * agg/par/topk.c - the heap of the best groups of a participant of the parallel Sift Aggregate (agg/par/topk.h).
 */
#include "postgres.h"

#include "agg/par/topk.h"
#include "agg/topn/topk_run.h"

struct SiftAggParTopK
{
	SiftAggTopKRun *run;
	bool		drained;
};

SiftAggParTopK *
sift_agg_par_topk_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc)
{
	SiftAggParTopK *t = MemoryContextAllocZero(cx, sizeof(SiftAggParTopK));

	t->run = sift_agg_topk_run_new(cx, spec, desc);
	return t;
}

SiftAggTopKRun *
sift_agg_par_topk_heap(const SiftAggParTopK *t)
{
	return t->run;
}

bool
sift_agg_par_topk_next(SiftAggParTopK *t, SiftAggParRun *r, Datum *values, bool *isnull)
{
	if (!t->drained)
	{
		const bool	emitted = sift_agg_par_next(r, values, isnull);

		t->drained = true;
		SIFT_INVARIANT(!emitted, "a run with a heap offers its groups there and emits none");
		sift_agg_topk_run_finish(t->run);
		sift_agg_par_run_publish(r);
	}
	return sift_agg_topk_run_next(t->run, values, isnull);
}

void
sift_agg_par_topk_end(SiftAggParTopK *t)
{
	sift_agg_topk_run_end(t->run);
}
