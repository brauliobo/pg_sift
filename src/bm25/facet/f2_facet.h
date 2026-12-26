/*
 * bm25/facet/f2_facet.h - Format 2.1 sift.facets() fast path over f2 columnar doc-values.
 */
#ifndef SIFT_BM25_FACET_F2_H
#define SIFT_BM25_FACET_F2_H

#include "postgres.h"
#include "fmgr.h"
#include "nodes/execnodes.h"
#include "utils/relcache.h"

#ifdef SIFT_TESTING
#define SIFT_FACET_STATS(X) \
	X(binds) X(chunks) X(dict_chunks) X(superblocks) X(opens) X(docs) X(terms) \
	X(ordered) X(consumed) X(order_mem_kb) X(order_disk_kb) X(peak_bytes) \
	X(f2_chunks) X(f2_sbs) X(partials) X(visits) X(comparisons) X(emitted) X(nulls) \
	X(sort_kb) X(handoff_bytes) X(partial_disk_kb) X(final_disk_kb)

typedef struct SiftFacetStats
{
#define FACET_FIELD(name) uint64 name;
	SIFT_FACET_STATS(FACET_FIELD)
#undef FACET_FIELD
} SiftFacetStats;

extern SiftFacetStats sift_facet_stats;
extern uint64 sift_facet_f2_hits;
extern uint64 sift_facet_f2_fallbacks;
#endif

#endif							/* SIFT_BM25_FACET_F2_H */
