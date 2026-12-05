/*
 * test/unit/col/f2/scope/added_keys.c - the members of the keys that prune the added parts and L0 slabs (col/f2/scope/added_keys.c): an empty pair map prunes
 * every part, the owned members of a map of any size make an IN list of exactly them, and past SIFT_F2S_OWN_IN_MAX of them the range they span, with no
 * allocation sized to the whole map.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/scope/added_keys.c"

#define MEMBER_LEAF 3

static SiftScopePairMap pm;
static int	modulus;
static SiftColPred got[2];
static int	ngot;
static int64 *got_vals;
static int	key_set_calls;

SiftScopePairMap *
sift_f2s_pairs(SiftF2ScopeParts *p)
{
	return &pm;
}

bool
sift_f2s_owns_any(SiftF2ScopeParts *p, int64 member, const int64 *keys, uint32 nkeys)
{
	return modulus > 0 && member % modulus == 0;
}

bool
sift_f2_key_set(Relation rel, const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks)
{
	key_set_calls++;
	ngot = npreds;
	memcpy(got, preds, npreds * sizeof(SiftColPred));
	got_vals = palloc((got[0].nvals + npreds) * sizeof(int64));
	for (int k = 0, at = 0; k < npreds; k++)
		for (int i = 0; i < got[k].nvals; i++)
			got_vals[at++] = got[k].vals[i].v.i;
	return true;
}

/* A pair map of n members, from n - 1 down to 0 and every other one negative: the order of ids a map need not keep */
static bool
keyset(uint32 n, int every, bool *empty)
{
	static const int64 fkey = 1;
	SiftF2ScopeCfg sc = {.member_leaf = MEMBER_LEAF,.time_leaf = -1};
	SiftF2ScopeParts p = {.sc = &sc,.nadd = 1,.fkeys = &fkey,.nfkeys = 1,.added_span = {.all = true}};
	SiftF2Rel	f = {.nkey = 1,.key_cols = {MEMBER_LEAF}};
	SiftManifestRead mr = {0};
	SiftF2KeySet ks;
	bool		r;

	pm = (SiftScopePairMap) {.nmembers = n,.member_ids = n > 0 ? palloc(n * sizeof(int64)) : NULL};
	for (uint32 i = 0; i < n; i++)
		pm.member_ids[i] = (int64) (n - 1 - i) * (i % 2 ? -1 : 1);
	modulus = every;
	key_set_calls = 0;
	r = sift_f2s_added_keyset(&p, &mr, &f, &ks, empty);
	if (pm.member_ids != NULL)
		pfree(pm.member_ids);
	return r;
}

static void
test_empty_map(void)
{
	bool		empty;

	SIFT_CHECK(!keyset(0, 1, &empty));
	SIFT_CHECK(empty);
	SIFT_CHECK(key_set_calls == 0);
}

/* Owned members past the first capacity, among a map far larger than them: the IN list holds each owned one, in the order of the map */
static void
test_in_list_exact(void)
{
	const uint32 n = 4 * SIFT_F2S_OWN_IN_MAX;
	const int	every = 997;
	int			want = 0;
	bool		empty;

	SIFT_CHECK(keyset(n, every, &empty) && !empty);
	SIFT_CHECK(ngot == 1 && got[0].op == SIFT_COLOP_IN && got[0].col == MEMBER_LEAF);
	for (uint32 i = 0; i < n; i++)
	{
		const int64 m = (int64) (n - 1 - i) * (i % 2 ? -1 : 1);

		if (m % every != 0)
			continue;
		SIFT_CHECKF(want < got[0].nvals && got_vals[want] == m, "owned member %d is " INT64_FORMAT, want, m);
		want++;
	}
	SIFT_CHECKF(got[0].nvals == want && want > 64, "%d values for %d owned members", got[0].nvals, want);
	pfree(got_vals);
}

/* No owned member among a map: every part pruned, no key set */
static void
test_none_owned(void)
{
	bool		empty;

	SIFT_CHECK(!keyset(1000, 0, &empty));
	SIFT_CHECK(empty && key_set_calls == 0);
}

/* Past SIFT_F2S_OWN_IN_MAX owned members, the range from the least to the greatest of them */
static void
test_range_past_cap(void)
{
	const uint32 n = 2 * SIFT_F2S_OWN_IN_MAX + 5;
	bool		empty;

	SIFT_CHECK(keyset(n, 1, &empty) && !empty);
	SIFT_CHECK(ngot == 2 && got[0].col == MEMBER_LEAF && got[1].col == MEMBER_LEAF);
	SIFT_CHECK(got[0].op == SIFT_COLOP_GE && got[1].op == SIFT_COLOP_LE);
	SIFT_CHECKF(got_vals[0] == -(int64) (n - 2) && got_vals[1] == (int64) (n - 1), "range " INT64_FORMAT ".." INT64_FORMAT, got_vals[0], got_vals[1]);
	pfree(got_vals);
}

int
main(void)
{
	test_empty_map();
	test_none_owned();
	test_in_list_exact();
	test_range_past_cap();
	return sift_check_summary();
}
