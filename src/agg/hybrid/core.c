/*
 * agg/hybrid/core.c - the two directions of a folded hybrid scan (agg/hybrid/core.h).
 */
#include "core/host.h"

#include "agg/hybrid/core.h"

SiftHybridDir
sift_hybrid_agg_choose(SiftHybridEst *est, SiftHybridCosts *costs)
{
	est->agg_mode = true;
	return sift_hybrid_choose(est, costs);
}

uint64
sift_hybrid_agg_b(SiftHybridRun *run, SiftHybridHitFn hits, void *hits_arg, bool reads_score, SiftHybridSink fold, void *fold_arg)
{
	uint64		chunks = 0;

	while (sift_hybrid_b_chunk(run, hits, hits_arg, reads_score))
	{
		sift_hybrid_b_emit(run, fold, fold_arg);
		chunks++;
	}
	return chunks;
}

uint64
sift_hybrid_agg_b_pages(SiftHybridRun *run, SiftHybridPageFn pages, void *pages_arg, SiftHybridSink fold, void *fold_arg)
{
	uint64		chunks = 0;

	while (sift_hybrid_b_chunk_pages(run, pages, pages_arg))
	{
		sift_hybrid_b_emit(run, fold, fold_arg);
		chunks++;
	}
	return chunks;
}
