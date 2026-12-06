/*
 * test_datum - the codes of a generic group key (agg/datum.c): a numeric NaN, which a scaled vector keeps as a NULL row its nan bits name, is a group of its own and not the NULL group;
 * the interner is asked once for each distinct value, whatever the batch it comes back in, and a dictionary code of a batch once.
 * The numerics are stand-ins: a NaN is a hash of the wire bytes numeric_recv would read, a number its scaled integer, and a code is the datum.
 */
#include "postgres.h"

#include "fmgr.h"
#include "lib/stringinfo.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/datum.c"
#include "agg/ht/rawkey.c"

static int	interned;
static int	found;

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

text *
cstring_to_text_with_len(const char *s, int len)
{
	return (text *) (uintptr_t) (1000 + (uint8) s[0]);
}

uint32
sift_genkey_intern(SiftGenKey *k, Datum value)
{
	interned++;
	return DatumGetUInt32(value);
}

uint32
sift_genkey_find(SiftGenKey *k, Datum value)
{
	found++;
	return DatumGetUInt32(value) == 125 ? 125 : 0;
}

static SiftAggGenKeys
keys_of(Oid typid, int scale, int64 *codes)
{
	return (SiftAggGenKeys) {.cx = CurrentMemoryContext,.scratch = CurrentMemoryContext,.nkeys = 1,.gen = {(SiftGenKey *) &interned},.typid = {typid},.scale = {scale},.codes = {codes}};
}

/* rows: 0 NaN, 1 NULL, 2 1.25, 3 NaN */
static void
test_nan_group(void)
{
	int64		data[4] = {0, 0, 125, 0};
	uint64		valid[SIFT_VEC_WORDS] = {0x4};
	uint64		nan[SIFT_VEC_WORDS] = {0x9};
	const SiftVec v = {.data = data,.valid = valid,.nan = nan,.len = 4,.dense = true,.type = SVEC_NUM64,.scale = 2};
	SiftBatchSel bs = {.n_raw = 4,.n_active = 4,.all_active = true,.mask = {0xF}};
	int64		codes[SIFT_VEC_LEN];
	SiftAggGenKeys g = keys_of(NUMERICOID, 2, codes);

	key_codes(&g, 0, &v, &bs, true);
	SIFT_CHECKF(g.valid[0][0] == 0xD, "the rows that have a group: %llx, not the NULL row alone", (unsigned long long) g.valid[0][0]);
	SIFT_CHECKF(codes[0] == (int64) DatumGetUInt32(sift_agg_numeric_nan()) && codes[3] == codes[0], "the NaN rows are the group of NaN");
	SIFT_CHECKF(codes[2] != codes[0], "1.25 is a group apart from NaN");
}

/* 1.25 and 2.50 over two batches: two values, two questions to the interner */
static void
test_interned_once(void)
{
	int64		data[4] = {125, 250, 125, 250};
	const SiftVec v = {.data = data,.all_valid = true,.len = 4,.dense = true,.type = SVEC_NUM64,.scale = 2};
	SiftBatchSel bs = {.n_raw = 4,.n_active = 4,.all_active = true,.mask = {0xF}};
	int64		codes[SIFT_VEC_LEN];
	SiftAggGenKeys g = keys_of(NUMERICOID, 2, codes);

	interned = 0;
	key_codes(&g, 0, &v, &bs, true);
	key_codes(&g, 0, &v, &bs, true);
	SIFT_CHECKF(interned == 2, "the interner was asked %d times for 2 values", interned);
	SIFT_CHECKF(codes[0] == 125 && codes[2] == 125 && codes[1] == 250 && codes[3] == 250, "the rows of a value have its code");
	sift_rawkeys_reset(g.raw[0][SVEC_NUM64]);
	key_codes(&g, 0, &v, &bs, true);
	SIFT_CHECKF(interned == 4, "a reset interner is asked again: %d", interned);
	found = 0;
	key_codes(&g, 0, &v, &bs, false);
	SIFT_CHECKF(interned == 4 && found == 4 && codes[0] == 125 && codes[1] == 0,
				"insert=false probes without interning: interned=%d found=%d", interned, found);
}

/* the codes 0 1 0 1 of a dictionary of "a" and "b": its two strings, one question each */
static void
test_dict_once(void)
{
	const uint32 off[] = {0, 1, 2};
	const SiftGranuleDict d = {.n = 2,.off = off,.bytes = "ab"};
	uint32		data[4] = {0, 1, 0, 1};
	const SiftVec v = {.data = data,.all_valid = true,.len = 4,.dense = true,.type = SVEC_DICT32,.dict = &d};
	SiftBatchSel bs = {.n_raw = 4,.n_active = 4,.all_active = true,.mask = {0xF}};
	int64		codes[SIFT_VEC_LEN];
	SiftAggGenKeys g = keys_of(TEXTOID, 0, codes);

	interned = 0;
	key_codes(&g, 0, &v, &bs, true);
	SIFT_CHECKF(interned == 2 && codes[0] == codes[2] && codes[1] == codes[3] && codes[0] != codes[1], "two strings, %d questions", interned);
}

int
main(void)
{
	test_nan_group();
	test_interned_once();
	test_dict_once();
	return sift_check_summary();
}
