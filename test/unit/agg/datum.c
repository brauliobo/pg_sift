/*
 * test_datum - the codes of a generic group key (agg/datum.c): a numeric NaN, which a scaled vector keeps as a NULL row its nan bits name, is a group of its own and not the NULL group.
 * The numerics are stand-ins: a NaN is a hash of the wire bytes numeric_recv would read, a number its scaled integer, and a code is the datum.
 */
#include "postgres.h"

#include "fmgr.h"
#include "lib/stringinfo.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/datum.c"

Oid
getBaseType(Oid typid)
{
	return typid;
}

Datum
DirectFunctionCall3Coll(PGFunction func, Oid collation, Datum arg1, Datum arg2, Datum arg3)
{
	const StringInfo wire = (StringInfo) DatumGetPointer(arg1);
	uint32		h = 2166136261u;

	for (int i = 0; i < wire->len; i++)
		h = (h ^ (uint8) wire->data[i]) * 16777619u;
	return UInt32GetDatum(h);
}

Datum
sift_agg_scaled_numeric(SiftI128 v, int scale)
{
	return UInt32GetDatum((uint32) v.lo);
}

uint32
sift_genkey_intern(SiftGenKey *k, Datum value)
{
	return DatumGetUInt32(value);
}

/* rows: 0 NaN, 1 NULL, 2 1.25, 3 NaN */
int
main(void)
{
	int64		data[4] = {0, 0, 125, 0};
	uint64		valid[SIFT_VEC_WORDS] = {0x4};
	uint64		nan[SIFT_VEC_WORDS] = {0x9};
	const SiftVec v = {.data = data,.valid = valid,.nan = nan,.len = 4,.dense = true,.type = SVEC_NUM64,.scale = 2};
	SiftBatchSel bs = {.n_raw = 4,.n_active = 4,.all_active = true,.mask = {0xF}};
	int64		codes[SIFT_VEC_LEN];
	uint64		out[SIFT_VEC_WORDS];

	sift_agg_key_codes(NULL, &v, NUMERICOID, 2, &bs, CurrentMemoryContext, codes, out);
	SIFT_CHECKF(out[0] == 0xD, "the rows that have a group: %llx, not the NULL row alone", (unsigned long long) out[0]);
	SIFT_CHECKF((out[0] & 1) && codes[0] == (int64) DatumGetUInt32(sift_agg_numeric_nan()) && codes[3] == codes[0], "the NaN rows are the group of NaN");
	SIFT_CHECKF((out[0] & 4) && codes[2] != codes[0], "1.25 is a group apart from NaN");
	return sift_check_summary();
}
