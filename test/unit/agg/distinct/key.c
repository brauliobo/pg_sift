/*
 * test_dkey - the bytes of a row of a COUNT(DISTINCT) key (agg/distinct/key.c): a numeric NaN, which a scaled vector keeps as a NULL row its nan bits name, is a value of
 * its own apart from NULL, and a column of 128-bit scaled numerics is a key as one of 64 bits is.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/distinct/key.c"

/* the bytes of row r of v */
static SiftDistinctKey
key_of(const SiftVec *v, uint32 r)
{
	SiftDistinctKey k;

	sift_dkey_init(&k, CurrentMemoryContext);
	sift_dkey_vec(&k, v, r, NULL);
	return k;
}

static bool
same_key(const SiftVec *v, uint32 a, uint32 b)
{
	SiftDistinctKey ka = key_of(v, a),
				kb = key_of(v, b);
	const bool	same = ka.len == kb.len && memcmp(ka.buf, kb.buf, ka.len) == 0;

	sift_dkey_free(&ka);
	sift_dkey_free(&kb);
	return same;
}

/* rows: 0 NaN, 1 NULL, 2 NaN, 3 a value, 4 the same value, 5 another */
static void
check_cells(SiftVecType type, void *data)
{
	uint64		valid[SIFT_VEC_WORDS] = {0x38};
	uint64		nan[SIFT_VEC_WORDS] = {0x05};
	const SiftVec v = {.data = data,.valid = valid,.nan = nan,.len = 6,.dense = true,.type = type,.scale = 2};

	SIFT_CHECKF(!same_key(&v, 0, 1), "type %d: a NaN is not NULL", (int) type);
	SIFT_CHECKF(same_key(&v, 0, 2), "type %d: two NaNs are one value", (int) type);
	SIFT_CHECKF(!same_key(&v, 0, 3), "type %d: a NaN is no number", (int) type);
	SIFT_CHECKF(same_key(&v, 3, 4) && !same_key(&v, 3, 5), "type %d: numbers by value", (int) type);
}

int
main(void)
{
	int64		n64[6] = {0, 0, 0, 125, 125, 126};
	SiftI128	n128[6] = {{0}, {0}, {0}, {.lo = 7,.hi = 1}, {.lo = 7,.hi = 1}, {.lo = 7,.hi = 2}};

	check_cells(SVEC_NUM64, n64);
	check_cells(SVEC_NUM128, n128);
	return sift_check_summary();
}
