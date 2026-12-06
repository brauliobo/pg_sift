/*
 * agg/fifo.c - the queue of tuples of agg/fifo.h.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/fifo.h"

void
sift_agg_fifo_open(SiftAggFifo *f, MemoryContext query_cx)
{
	MemoryContext old = MemoryContextSwitchTo(query_cx);

	f->row_cx = AllocSetContextCreate(query_cx, "sift agg tuple", ALLOCSET_SMALL_SIZES);
	f->store = tuplestore_begin_heap(false, false, Max(work_mem, SIFT_AGG_FIFO_MIN_KB));
	MemoryContextSwitchTo(old);
}

void
sift_agg_fifo_put(SiftAggFifo *f, TupleDesc desc, const Datum *values, const bool *isnull)
{
	tuplestore_putvalues(f->store, desc, (Datum *) values, (bool *) isnull);
	MemoryContextReset(f->row_cx);
}

/* a tuple read back from the file is the slot's, freed when the next is stored: it is made in the queue's context, which outlives the caller's per-tuple one */
TupleTableSlot *
sift_agg_fifo_get(SiftAggFifo *f, TupleTableSlot *slot)
{
	MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(f->store));
	const bool	got = tuplestore_gettupleslot(f->store, true, false, slot);

	MemoryContextSwitchTo(old);
	if (got)
		return slot;
	tuplestore_clear(f->store);
	return NULL;
}

void
sift_agg_fifo_clear(SiftAggFifo *f)
{
	tuplestore_clear(f->store);
}

void
sift_agg_fifo_close(SiftAggFifo *f)
{
	if (f->store != NULL)
		tuplestore_end(f->store);
	if (f->row_cx != NULL)
		MemoryContextDelete(f->row_cx);
	*f = (SiftAggFifo) {0};
}
