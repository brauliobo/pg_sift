#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

static Size largest;
static uint32 huge_allocs;

static void *
track_palloc(Size n)
{
	largest = Max(largest, n);
	return palloc(n);
}

static void *
track_repalloc(void *p, Size n)
{
	largest = Max(largest, n);
	return repalloc(p, n);
}

static void *
track_huge(MemoryContext cx, Size n)
{
	huge_allocs++;
	largest = Max(largest, n);
	return MemoryContextAllocHuge(cx, n);
}

#define palloc(n)		track_palloc(n)
#define repalloc(p, n)	track_repalloc(p, n)
#define MemoryContextAllocHuge(cx, n) track_huge(cx, n)
#include "col/f2/scope/twohop.c"
#undef palloc
#undef repalloc
#undef MemoryContextAllocHuge

volatile sig_atomic_t InterruptPending = false;

struct SiftScopeSpool
{
	SiftScopeMemberKey *v;
	uint32		n;
	uint32		cap;
	uint32		at;
};

SiftScopeSpool *
sift_scope_spool_new(SiftMemTracker *mem, SiftScopeRun kind)
{
	return calloc(1, sizeof(SiftScopeSpool));
}

void
sift_scope_spool_put(SiftScopeSpool *s, int64 a, int64 b)
{
	if (s->n == s->cap)
		s->v = realloc(s->v, sizeof(*s->v) * (s->cap = Max(64, 2 * s->cap)));
	s->v[s->n++] = (SiftScopeMemberKey) {a, b};
}

static int
row_order(const void *a, const void *b)
{
	const SiftScopeMemberKey *x = a,
			   *y = b;

	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->key < y->key ? -1 : x->key > y->key;
}

SiftScopeSpool *
sift_scope_spool_sort(SiftScopeSpool *s)
{
	if (s->n > 0)
		qsort(s->v, s->n, sizeof(*s->v), row_order);
	s->at = 0;
	return NULL;
}

void
sift_scope_spool_seek(SiftScopeSpool *s, uint64 row)
{
	SIFT_CHECK(row <= s->n);
	s->at = row;
}

bool
sift_scope_spool_next(SiftScopeSpool *s, int64 *a, int64 *b)
{
	if (s->at == s->n)
		return false;
	*a = s->v[s->at].member;
	*b = s->v[s->at++].key;
	return true;
}

void
sift_scope_spool_free(SiftScopeSpool *s)
{
	free(s->v);
	free(s);
}

static uint64 seed = 88172645463325252u;

static uint32
rnd(uint32 n)
{
	seed ^= seed << 13;
	seed ^= seed >> 7;
	seed ^= seed << 17;
	return (uint32) (seed % n);
}

static void
same_map(const SiftScopePairMap *x, const SiftScopePairMap *y)
{
	SIFT_CHECK(x->nkeys == y->nkeys && x->nmembers == y->nmembers && x->npairs == y->npairs);
	SIFT_CHECK(memcmp(x->scope_keys, y->scope_keys, sizeof(int64) * x->nkeys) == 0);
	SIFT_CHECK(memcmp(x->member_ids, y->member_ids, sizeof(int64) * x->nmembers) == 0);
	SIFT_CHECK(memcmp(x->offsets, y->offsets, sizeof(uint64) * ((uint64) x->nmembers + 1)) == 0);
	SIFT_CHECK(memcmp(x->key_ordinals, y->key_ordinals, sizeof(uint32) * x->npairs) == 0);
}

static void
matches_join(int round)
{
	bool		present[16][64] = {0};
	SiftScopeSpool *groups = sift_scope_spool_new(NULL, SIFT_RUN_READ);
	SiftScopeSpool *hop = sift_scope_spool_new(NULL, SIFT_RUN_READ);
	SiftScopeSpool *pairs = sift_scope_spool_new(NULL, SIFT_RUN_INDEXED);
	SiftScopeSpool *expected = sift_scope_spool_new(NULL, SIFT_RUN_INDEXED);

	for (int i = 0; i < round * 32; i++)
	{
		int			group = rnd(16), key = rnd(64);

		present[group][key] = true;
		sift_scope_spool_put(groups, group, key);
	}
	for (int i = 0; i < 64; i++)
	{
		int			group = rnd(16), member = rnd(32);

		sift_scope_spool_put(hop, group, member);
		for (int key = 0; key < 64; key++)
			if (present[group][key])
				sift_scope_spool_put(expected, member, key);
	}
	join_via(groups, hop, pairs);
	SIFT_CHECK(pairs->n == expected->n);
	for (int multi = 1; multi >= 0; multi--)
	{
		SiftScopePairMap *actual = sift_spm_build(pairs->v, pairs->n, multi);
		SiftScopePairMap *wanted = sift_spm_build(expected->v, expected->n, multi);

		same_map(actual, wanted);
		sift_spm_free(actual);
		sift_spm_free(wanted);
	}
	sift_scope_spool_free(groups);
	sift_scope_spool_free(hop);
	sift_scope_spool_free(pairs);
	sift_scope_spool_free(expected);
}

static void
large_group(void)
{
	SiftScopeSpool *groups = sift_scope_spool_new(NULL, SIFT_RUN_READ);
	SiftScopeSpool *hop = sift_scope_spool_new(NULL, SIFT_RUN_READ);
	SiftScopeSpool *pairs = sift_scope_spool_new(NULL, SIFT_RUN_INDEXED);

	for (int i = 0; i < 32768; i++)
		sift_scope_spool_put(groups, 1, i);
	sift_scope_spool_put(hop, 1, 7);
	sift_scope_spool_put(hop, 1, 8);
	largest = huge_allocs = 0;
	join_via(groups, hop, pairs);
	SIFT_CHECK(largest <= 131072 && huge_allocs == 0);
	SIFT_CHECK(pairs->n == 65536);
	for (uint32 i = 0; i < pairs->n; i++)
		SIFT_CHECK(pairs->v[i].member == 7 + i / 32768 && pairs->v[i].key == i % 32768);
	sift_scope_spool_free(groups);
	sift_scope_spool_free(hop);
	sift_scope_spool_free(pairs);
}

static void
uint64_offsets(void)
{
	int64		members[2] = {10, 20};
	uint64		offsets[3] = {(uint64) UINT32_MAX + 5, (uint64) UINT32_MAX + 7, (uint64) UINT32_MAX + 8};
	int64		keys[2] = {100, 200};
	SiftScopePairMap pm = {.nmembers = 2, .npairs = (uint64) UINT32_MAX + 8, .nkeys = 2,
		.member_ids = members, .offsets = (void *) offsets, .scope_keys = keys};
	uint64		lo = 0,
				hi = 0;
	int64		multi = 0;

	SIFT_CHECK(sizeof(*((SiftScopePairMap *) 0)->offsets) == sizeof(uint64));
	SIFT_CHECK(sizeof(((SiftScopePairMap *) 0)->npairs) == sizeof(uint64));
	SIFT_CHECK(sift_spm_find(&pm, 10, &lo, &hi));
	SIFT_CHECK(lo == (uint64) UINT32_MAX + 5 && hi == (uint64) UINT32_MAX + 7);
	SIFT_CHECK(sift_spm_find(&pm, 20, &lo, &hi));
	SIFT_CHECK(lo == (uint64) UINT32_MAX + 7 && hi == (uint64) UINT32_MAX + 8);
	SIFT_CHECK(sift_spm_first_multi(&pm, &multi) && multi == 10);
	SIFT_CHECK(sift_spm_single_pct(&pm) == 50);
}

int
main(void)
{
	uint64_offsets();
	for (int round = 0; round < 64; round++)
		matches_join(round);
	large_group();
	return sift_check_summary();
}
