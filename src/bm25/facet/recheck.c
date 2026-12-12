/*
 * bm25/facet/recheck.c - the visibility and the indexed text of a match of sift.facets(), for the phrase recheck of its plan (bm25/facet/recheck.h).
 */
#include "postgres.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "executor/executor.h"

#include "bm25/doc.h"
#include "bm25/facet/recheck.h"

void
sift_facet_recheck_begin(SiftFacetRecheck *r, Relation heap, Relation index, Snapshot snapshot, uint32 dir_version)
{
	r->index = index;
	r->estate = CreateExecutorState();
	r->iinfo = BuildIndexInfo(index);
	r->slot = table_slot_create(heap, NULL);
	sift_vis_begin(&r->vis, heap, snapshot, index, dir_version);
}

bool
sift_facet_recheck_verify(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	SiftFacetRecheck *r = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	if (!sift_vis_fetch(&r->vis, tid, r->slot))
		return false;
	if (!want_doc)
		return true;
	ResetPerTupleExprContext(r->estate);
	GetPerTupleExprContext(r->estate)->ecxt_scantuple = r->slot;
	FormIndexDatum(r->iinfo, r->slot, r->estate, values, isnull);
	*doc = sift_bm25_assemble_doc(r->index, values, isnull, CurrentMemoryContext);
	return *doc != NULL;
}

void
sift_facet_recheck_end(SiftFacetRecheck *r)
{
	sift_vis_end(&r->vis);
	ExecDropSingleTupleTableSlot(r->slot);
	FreeExecutorState(r->estate);
}
