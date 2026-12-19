/*
 * test/unit/col/f2/preagg/dist_values.c - col/f2/preagg/distinct_read.c: sift_preagg_dist_values writes at most cap values of a set of distinct values and answers more than cap when the set
 * holds more (its reader then scans the granule), in every mode; a list of 64-bit values whose count is past the budget of a list or past its bytes is corrupt data, never an empty set.
 */
#include "postgres.h"

#include "col/f2/preagg/distinct.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

typedef struct Call
{
	SiftPreaggDistRef ref;
	const uint8 *bytes;
	int64	   *out;
	uint32		cap;
	uint32		n;
} Call;

static void
call(void *arg)
{
	Call	   *c = arg;

	c->n = sift_preagg_dist_values(&c->ref, c->bytes, c->out, c->cap);
}

/* n values in an output of exactly cap (so that AddressSanitizer sees a write past it) */
static uint32
values(SiftPreaggDistRef ref, const uint8 *bytes, uint32 cap, int64 *first)
{
	Call		c = {.ref = ref,.bytes = bytes,.out = palloc(Max(cap, 1) * sizeof(int64)),.cap = cap};

	SIFT_CHECKF(pgshim_try(call, &c), "mode %u: %s", ref.mode, pgshim_errmsg);
	if (first != NULL && c.n > 0 && c.n <= cap)
		*first = c.out[0];
	pfree(c.out);
	return c.n;
}

static void
expect_corrupt(SiftPreaggDistRef ref, const uint8 *bytes, const char *what)
{
	Call		c = {.ref = ref,.bytes = bytes,.out = palloc(SIFT_PAG_DIST_LIST_MAX * sizeof(int64)),.cap = SIFT_PAG_DIST_LIST_MAX};
	bool		ok = pgshim_try(call, &c);

	SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED && strstr(pgshim_errmsg, "longer than its bytes") != NULL, "%s: %s", what, ok ? "read" : pgshim_errmsg);
	pgshim_reset();
}

static void
test_u32_list(void)
{
	const uint32 codes[] = {3, 9, 27};
	const SiftPreaggDistRef ref = {.len = sizeof(codes),.mode = SIFT_PDIST_U32_LIST};
	int64		first = -1;

	SIFT_CHECK(values(ref, (const uint8 *) codes, 3, &first) == 3 && first == 3);
	SIFT_CHECK(values(ref, (const uint8 *) codes, 2, NULL) == 3);
	SIFT_CHECK(values(ref, (const uint8 *) codes, 0, NULL) == 1);
}

static void
test_dict_bm(void)
{
	uint8		bm[SIFT_PAG_DIST_BM_BITS / 8 + 8];
	const SiftPreaggDistRef ref = {.len = sizeof(bm),.mode = SIFT_PDIST_DICT_BM};

	memset(bm, 0xFF, sizeof(bm));
	SIFT_CHECK(values(ref, bm, SIFT_PAG_DIST_BM_BITS, NULL) == SIFT_PAG_DIST_BM_BITS + 1);
	SIFT_CHECK(values((SiftPreaggDistRef) {.len = SIFT_PAG_DIST_BM_BITS / 8,.mode = SIFT_PDIST_DICT_BM}, bm, SIFT_PAG_DIST_BM_BITS, NULL) == SIFT_PAG_DIST_BM_BITS);
	SIFT_CHECK(values((SiftPreaggDistRef) {.len = 2,.mode = SIFT_PDIST_DICT_BM}, bm, 15, NULL) == 16);
}

static void
test_i64_list(void)
{
	uint8		bytes[SIFT_PAG_DIST_LIST_MAX * sizeof(int64) + SIFT_PAG_DIST_LIST_MAX / 4];
	const int64 vals[] = {-5, 7, 11};
	int64		first = 0;

	memset(bytes, 0, sizeof(bytes));
	memcpy(bytes, vals, sizeof(vals));
	bytes[sizeof(vals)] = 1 | (0 << 2) | (3 << 4);
	SIFT_CHECK(values((SiftPreaggDistRef) {.len = sizeof(vals) + 1,.mode = SIFT_PDIST_I64_LIST,.count = 3}, bytes, 2, &first) == 2 && first == -5);
	SIFT_CHECK(values((SiftPreaggDistRef) {.len = sizeof(vals) + 1,.mode = SIFT_PDIST_I64_LIST,.count = 3}, bytes, 1, NULL) == 2);
	expect_corrupt((SiftPreaggDistRef) {.len = sizeof(vals),.mode = SIFT_PDIST_I64_LIST,.count = 3}, bytes, "a list without its multiplicities");
	expect_corrupt((SiftPreaggDistRef) {.len = sizeof(vals) + 1,.mode = SIFT_PDIST_I64_LIST,.count = 4}, bytes, "a count past the bytes");
	expect_corrupt((SiftPreaggDistRef) {.len = sizeof(bytes),.mode = SIFT_PDIST_I64_LIST,.count = SIFT_PAG_DIST_LIST_MAX + 1}, bytes, "a count past the budget of a list");
}

int
main(void)
{
	pgshim_keep();
	test_u32_list();
	test_dict_bm();
	test_i64_list();
	printf("dist values: sets past cap answer more than cap, damaged lists are corrupt data\n");
	return sift_check_summary();
}
