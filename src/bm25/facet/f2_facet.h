/*
 * bm25/facet/f2_facet.h - Format 2.1 sift.facets() fast path over f2 columnar doc-values.
 */
#ifndef SIFT_BM25_FACET_F2_H
#define SIFT_BM25_FACET_F2_H

#include "postgres.h"
#include "fmgr.h"
#include "nodes/execnodes.h"
#include "utils/relcache.h"

/*
 * Try to answer sift.facets() in a single pass over a covering f2 columnar store
 * (sift_table or sift_col index) driven by the compact BM25 match bitmap.
 * Returns true if handled, false to fall back to the keyword-index dictionary walk.
 */
extern bool sift_facets_try_f2(ReturnSetInfo *rsinfo, Relation heap, Relation index, Relation findex,
							   const char *query, int qlen, int64 lim, bool nulls, MemoryContext mcxt);

#ifdef SIFT_TESTING
extern uint64 sift_facet_f2_hits;
extern uint64 sift_facet_f2_fallbacks;
#endif

#endif							/* SIFT_BM25_FACET_F2_H */
