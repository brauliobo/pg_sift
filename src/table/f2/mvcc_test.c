#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "fmgr.h"
#include "utils/array.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "core/catname.h"
#include "core/memtrack.h"
#include "table/f2/tbl.h"

PG_FUNCTION_INFO_V1(sift_test_f2_filter_pages);

Datum
sift_test_f2_filter_pages(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Datum	   *pages;
	int			npages;
	int			n = PG_GETARG_INT32(2);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift test filter pages");
	MemoryContext old;
	IndexFetchTableData *fetch;
	Size		before;
	Size		growth;

	deconstruct_array_builtin(PG_GETARG_ARRAYTYPE_P(1), TIDOID, &pages, NULL, &npages);
	old = MemoryContextSwitchTo(cx);
	fetch = sift_table_index_fetch_begin(rel);
	before = MemoryContextMemAllocated(cx, true);
	for (int i = 0; i < n; i++)
	{
		uint64		mask[SIFT_TBL_OFFMASK_WORDS];
		ItemPointer tid = (ItemPointer) DatumGetPointer(pages[i % npages]);

		memset(mask, 0xff, sizeof(mask));
		sift_tbl_f2_fetch_filter_page(fetch, GetActiveSnapshot(), ItemPointerGetBlockNumber(tid), mask);
	}
	growth = MemoryContextMemAllocated(cx, true) - before;
	table_index_fetch_end(fetch);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64(growth);
}

#endif
