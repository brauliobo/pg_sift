/*
 * table/f2/lock/test.c - sift._test_rowlock_stats(): the entries of tier 1 of the row locks of a sift_table, in the table and in the chunks of the stripes that filled, and the chunks the area gave and got no back.
 * sift._test_rowlock_staged(): the entries that announce a staged insert.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "table/f2/lock/esc.h"

PG_FUNCTION_INFO_V1(sift_test_rowlock_stats);

Datum
sift_test_rowlock_stats(PG_FUNCTION_ARGS)
{
	SiftRowLockShmLayout *layout = sift_lock_shm_attach();
	SiftRowLockCount total = {0};
	TupleDesc	desc;
	Datum		v[3];
	bool		n[3] = {false};

	if (get_call_result_type(fcinfo, NULL, &desc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	for (int si = 0; layout != NULL && si < SIFT_ROWLOCK_PARTITIONS; si++)
	{
		SiftRowLockCount c;

		sift_rowlock_stripe_acquire(&layout->rows, si, LW_SHARED);
		c = sift_rowlock_count(&layout->rows, si);
		LWLockRelease(&layout->rows.hdr[si].lock);
		total.in_table += c.in_table;
		total.in_chunks += c.in_chunks;
	}
	v[0] = Int64GetDatum(total.in_table);
	v[1] = Int64GetDatum(total.in_chunks);
	v[2] = Int64GetDatum(layout == NULL ? 0 : sift_rowlock_chunks_out(&layout->rows));
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, n)));
}

static bool
count_staged(SiftRowLockEntry *e, void *arg)
{
	*(int64 *) arg += (e->flags & SIFT_ROWLOCK_STAGED_INSERT) != 0;
	return false;
}

PG_FUNCTION_INFO_V1(sift_test_rowlock_staged);

Datum
sift_test_rowlock_staged(PG_FUNCTION_ARGS)
{
	SiftRowLockShmLayout *layout = sift_lock_shm_attach();
	int64		staged = 0;

	for (int si = 0; layout != NULL && si < SIFT_ROWLOCK_PARTITIONS; si++)
	{
		sift_rowlock_stripe_acquire(&layout->rows, si, LW_EXCLUSIVE);
		sift_rowlock_sweep(&layout->rows, si, count_staged, &staged);
		LWLockRelease(&layout->rows.hdr[si].lock);
	}
	PG_RETURN_INT64(staged);
}

#endif
