#include "postgres.h"

#ifdef SIFT_TESTING
#include "access/table.h"
#include "executor/instrument.h"
#include "utils/snapmgr.h"

#include "col/f2/test_int.h"
#include "core/catname.h"
#include "core/cmp.h"

PG_FUNCTION_INFO_V1(sift_test_f2_hold_track_meta);
PG_FUNCTION_INFO_V1(sift_test_f2_track_read);

Datum
sift_test_f2_hold_track_meta(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer buf = sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE);

	sift_test_hold(PG_GETARG_INT64(1));
	UnlockReleaseBuffer(buf);
	index_close(index, AccessShareLock);
	PG_RETURN_VOID();
}

static int64
track_read_us(Relation index, Relation heap)
{
	instr_time start, elapsed;

	INSTR_TIME_SET_CURRENT(start);
	bool heard = sift_f2_deletes_heard(index, heap, GetActiveSnapshot());
	INSTR_TIME_SET_CURRENT(elapsed);
	INSTR_TIME_SUBTRACT(elapsed, start);
	return (heard ? 1 : -1) * (1 + (int64) INSTR_TIME_GET_MICROSEC(elapsed));
}

Datum
sift_test_f2_track_read(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
	bool sample = PG_GETARG_BOOL(1);
	int64 us = track_read_us(index, heap);

	if (sample && us > 0)
	{
		SiftColMetaPageData m = sift_col_meta_read(index);
		int64 timings[9];

		for (int i = 0; i < lengthof(timings); i++)
		{
			sift_col_meta_set_probed(index, m.track_witness, m.track_xid);
			timings[i] = track_read_us(index, heap);
		}
		qsort(timings, lengthof(timings), sizeof(*timings), sift_cmp_i64);
		us = timings[0] < 0 ? timings[0] : timings[lengthof(timings) / 2];
	}
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	PG_RETURN_INT64(us);
}

#endif
