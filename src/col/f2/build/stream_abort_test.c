/*
 * col/f2/build/stream_abort_test.c - a failed fallback write restores the caller's interrupt holdoff.
 *
 * check-memory: allow-allocs one stream writer
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/table.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "utils/builtins.h"

#include "col/f2/build/stream_int.h"
#include "core/catname.h"

PG_FUNCTION_INFO_V1(sift_test_part_stream_abort_holdoff);

/* Two fallback pages, then the error a failed write raises. holdoff is the count abort is entered with. */
Datum
sift_test_part_stream_abort_holdoff(PG_FUNCTION_ARGS)
{
	Relation	rel = table_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	uint32		caller = (uint32) PG_GETARG_INT32(1);
	SiftPartStreamWriter *volatile w = palloc0(sizeof(*w));
	BlockNumber blk = RelationGetNumberOfBlocks(rel);
	MemoryContext cx = CurrentMemoryContext;
	uint32		session = InterruptHoldoffCount;
	uint32 volatile after = caller;
	bool volatile failed = false;
	bool		local = RelationUsesLocalBuffers(rel);
	text	   *result;

	w->rel = rel;
	w->extlist_blk = InvalidBlockNumber;
	w->hdr_blk = InvalidBlockNumber;
	sift_bulk_begin(&w->fallback_w, rel);
	w->fallback_open = true;
	PG_TRY();
	{
		(void) sift_bulk_page(&w->fallback_w, blk);
		(void) sift_bulk_page(&w->fallback_w, blk + 1);
		/* check-errors: allow */
		ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR), errmsg("fallback write failed")));
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(cx);
		FlushErrorState();
		InterruptHoldoffCount = caller;
		sift_part_stream_abort(w);
		after = InterruptHoldoffCount;
		failed = true;
	}
	PG_END_TRY();
	InterruptHoldoffCount = session;
	pfree(w);
	table_close(rel, RowExclusiveLock);
	SIFT_INVARIANT(failed, "the fallback write raised");
	result = cstring_to_text(psprintf("%s %u", local ? "local" : "shared", after));
	PG_RETURN_TEXT_P(result);
}

#endif							/* SIFT_TESTING */
