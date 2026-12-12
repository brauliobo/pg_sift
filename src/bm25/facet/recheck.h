/*
 * bm25/facet/recheck.h - what sift.facets() asks of a match for the phrase recheck of its plan, on both formats: whether its row is visible, and the indexed text of it.
 */
#ifndef SIFT_BM25_FACET_RECHECK_H
#define SIFT_BM25_FACET_RECHECK_H

#include "postgres.h"
#include "nodes/execnodes.h"
#include "utils/relcache.h"

#include "core/visibility/visibility.h"

typedef struct SiftFacetRecheck
{
	Relation	index;
	SiftVis		vis;
	IndexInfo  *iinfo;
	TupleTableSlot *slot;
	EState	   *estate;
} SiftFacetRecheck;

extern void sift_facet_recheck_begin(SiftFacetRecheck *r, Relation heap, Relation index, Snapshot snapshot, uint32 dir_version);
/* The SiftVerifyFn of the plan (bm25/eval/eval.h): arg is the SiftFacetRecheck */
extern bool sift_facet_recheck_verify(void *arg, ItemPointer tid, bool want_doc, text **doc);
extern void sift_facet_recheck_end(SiftFacetRecheck *r);

#endif							/* SIFT_BM25_FACET_RECHECK_H */
