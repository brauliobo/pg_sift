/*
 * agg/win/datebin_pg.c - the PostgreSQL side of agg/win/datebin.h.
 */
#include "agg/win/datebin_pg.h"

#include "agg/datum.h"

void
sift_datebin_raise(SiftDateBinStatus s)
{
	int			code;

	switch (s)
	{
		case SDB_OK:
			return;
		case SDB_STRIDE_MONTHS:
			code = ERRCODE_FEATURE_NOT_SUPPORTED;
			break;
		default:
			code = ERRCODE_DATETIME_VALUE_OUT_OF_RANGE;
			break;
	}
	ereport(ERROR, (errcode(code), errmsg("%s", sift_datebin_message(s))));
}

Datum
sift_numavg_datum(const SiftNumAvg *a)
{
	const uint64 words[] = {(uint64) a->mag, (uint64) (a->mag >> 64)};

	Assert(a->ok);
	return sift_agg_numeric_from_words(words, lengthof(words), a->neg, a->scale);
}
