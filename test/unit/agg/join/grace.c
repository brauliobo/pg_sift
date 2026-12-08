/*
 * agg/join/grace.c - the limits of the partitioned hash join: a row whose key and payload together pass one allocation (or wrap 32 bits) fails naming it before
 * anything is copied, and the loops over a skewed bucket (the pairs of a probe row, the rehash of the table) take a cancel.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/join/grace.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = false;
ErrorContextCallback *error_context_stack = NULL;
static int	interrupts;
static int	emitted;

int
set_errcontext_domain(const char *domain)
{
	(void) domain;
	return 0;
}

int
errcontext_msg(const char *fmt,...)
{
	(void) fmt;
	return 0;
}

void
ProcessInterrupts(void)
{
	InterruptPending = false;
	interrupts++;
	ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
}

typedef struct Row
{
	SiftGraceJoin *j;
	const void *key;
	uint32		klen;
	const void *payload;
	uint32		plen;
	int			n;
	int			cancel_at;
} Row;

static SiftGraceJoin *
join_new(void)
{
	return sift_gjoin_create(CurrentMemoryContext, SGJ_INNER, (uint64) 64 << 20, 0);
}

static void
build(void *arg)
{
	Row		   *r = arg;

	for (int i = 0; i < r->n; i++)
	{
		if (i == r->cancel_at)
			InterruptPending = true;
		sift_gjoin_build(r->j, r->key, r->klen, false, r->payload, r->plen);
	}
}

static void
probe(void *arg)
{
	Row		   *r = arg;

	SiftJoinPair pair;

	sift_gjoin_probe(r->j, r->key, r->klen, false, r->payload, r->plen);
	while (sift_gjoin_probe_next(r->j, &pair))
		if (++emitted == 1)
			InterruptPending = true;
}

static void
test_row_over_1gb_fails_naming_it(void)
{
	Row			r = {.j = join_new(),.key = palloc(600 << 20),.klen = 600 << 20,.payload = palloc(600 << 20),.plen = 600 << 20,.n = 1,.cancel_at = -1};

	SIFT_CHECK(!pgshim_try(build, &r));
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED && strstr(pgshim_errmsg, "a row of a hash join") != NULL, "%s", pgshim_errmsg);
	pgshim_reset();
}

static void
test_row_past_4gb_does_not_wrap(void)
{
	static const uint8 small[16];
	Row			r = {.j = join_new(),.key = small,.klen = 0xC0000000u,.payload = small,.plen = 0x50000000u,.n = 1,.cancel_at = -1};

	SIFT_CHECK(!pgshim_try(build, &r));
	SIFT_CHECKF(strstr(pgshim_errmsg, "a row of a hash join") != NULL, "%s", pgshim_errmsg);
	r.j = join_new();
	sift_gjoin_build_done(r.j);
	SIFT_CHECK(!pgshim_try(probe, &r));
	SIFT_CHECKF(strstr(pgshim_errmsg, "a row of a hash join") != NULL, "the probe side too: %s", pgshim_errmsg);
	pgshim_reset();
}

static void
test_skewed_bucket_takes_a_cancel(void)
{
	const uint32 key = 42,
				payload = 7;
	Row			r = {.j = join_new(),.key = &key,.klen = sizeof(key),.payload = &payload,.plen = sizeof(payload),.n = 1000,.cancel_at = 64};

	interrupts = 0;
	SIFT_CHECKF(!pgshim_try(build, &r) && interrupts == 1, "the rehash of a table takes a cancel: %d", interrupts);
	r.j = join_new();
	r.cancel_at = -1;
	SIFT_CHECK(pgshim_try(build, &r));
	sift_gjoin_build_done(r.j);
	emitted = 0;
	SIFT_CHECKF(!pgshim_try(probe, &r) && interrupts == 2 && emitted == 1, "the pairs of one key take a cancel: %d after %d pairs", interrupts, emitted);
	InterruptPending = false;
	pgshim_reset();
}

static void
grow_huge_tab(void *arg)
{
	GjTab	   *t = arg;
	const uint32 key = 1,
				payload = 2;

	/* Rehash buckets past MaxAllocSize (4B * 2^28 = 1 GiB) with nrows = 0 */
	gj_tab_rehash(t, CurrentMemoryContext, 1u << 28);
	pfree(t->head);
	t->head = NULL;
	t->hcap = 0;

	/* Grow rows past MaxAllocSize (32B * 2^25 = 1 GiB) via repalloc_huge without rehashing */
	t->hcap = 1u << 25;
	t->head = MemoryContextAllocZero(CurrentMemoryContext, sizeof(uint32) * (Size) t->hcap);
	t->rows = MemoryContextAlloc(CurrentMemoryContext, sizeof(GjRow) * 64);
	t->rcap = 1u << 24;
	t->nrows = t->rcap;
	gj_tab_insert(t, CurrentMemoryContext, 1, &key, sizeof(key), &payload, sizeof(payload));
}

static void
test_large_work_mem_budget_and_huge_tab(void)
{
	const uint64 big_wm = (uint64) 4 << 30;
	SiftGraceJoin *j = sift_gjoin_create(CurrentMemoryContext, SGJ_INNER, big_wm, 0);
	GjTab		t;

	SIFT_CHECKF(j->budget == big_wm / 2, "budget capped at MaxAllocSize/2: got %llu want %llu",
				(unsigned long long) j->budget, (unsigned long long) (big_wm / 2));
	sift_gjoin_free(j);
	gj_tab_init(&t, big_wm / 2);
	SIFT_CHECKF(pgshim_try(grow_huge_tab, &t), "huge GjTab alloc failed: %s", pgshim_errmsg);
	SIFT_CHECKF(t.rcap == (1u << 25), "huge rows grow failed: rcap=%u", t.rcap);
	gj_tab_free(&t);
	pgshim_reset();
}

static void
skew_build_and_evict(void *arg)
{
	uint64	   *peak_out = arg;
	const uint64 budget = 64 * 1024;
	SiftGraceJoin *j = sift_gjoin_create(CurrentMemoryContext, SGJ_INNER, budget * 2, 0);
	char		payload[1024];

	memset(payload, 'x', sizeof(payload));
	SIFT_CHECK(j->budget == budget);
	/* 4x skewed payload spill: many identical keys force gj_evict without 4x peak */
	for (uint32 i = 0; i < 200; i++)
	{
		uint32		k = (i % 4 == 0) ? 1 : i;

		sift_gjoin_build(j, &k, sizeof(k), false, payload, sizeof(payload));
	}
	sift_gjoin_build_done(j);
	SIFT_CHECKF(j->st.peak_bytes <= (budget * 5) / 2, "skewed grace join peak %llu > 2.5x budget %llu",
				(unsigned long long) j->st.peak_bytes, (unsigned long long) ((budget * 5) / 2));
	SIFT_CHECK(gj_nparts(1ULL << 30, budget) <= Max(SIFT_SPILL_MIN_PARTS, budget / (2 * 8192)));
	*peak_out = j->st.peak_bytes;
	sift_gjoin_free(j);
}

static void
test_skew_evict_peak_within_budget(void)
{
	uint64		peak = 0;

	SIFT_CHECKF(pgshim_try(skew_build_and_evict, &peak), "skew_build_and_evict failed: %s", pgshim_errmsg);
	SIFT_CHECK(peak > 0);
	pgshim_reset();
}

static bool
odd_probe_filter(void *ctx, const SiftJoinPair *pair)
{
	uint32		pv = 0;

	(void) ctx;
	memcpy(&pv, pair->probe, sizeof(pv));
	return (pv & 1u) != 0;
}

static void
test_right_full_and_residual_filter(void)
{
	/* SGJ_FULL: matched build, unmatched build, NULL-key build, unmatched probe, NULL-key probe */
	SiftGraceJoin *j = sift_gjoin_create(CurrentMemoryContext, SGJ_FULL, (uint64) 64 << 20, 0);
	SiftJoinPair pair;
	int			matched = 0,
				unmatched_probe = 0,
				unmatched_build = 0;

	for (uint32 k = 1; k <= 4; k++)
		sift_gjoin_build(j, &k, sizeof(k), false, &k, sizeof(k));
	sift_gjoin_build_done(j);
	for (uint32 k = 3; k <= 6; k++)
	{
		sift_gjoin_probe(j, &k, sizeof(k), false, &k, sizeof(k));
		while (sift_gjoin_probe_next(j, &pair))
		{
			matched += (pair.probe != NULL && pair.build != NULL);
			unmatched_probe += (pair.probe != NULL && pair.build == NULL);
		}
	}
	{
		const uint32 nk = 88;

		sift_gjoin_probe(j, NULL, 0, true, &nk, sizeof(nk));
		while (sift_gjoin_probe_next(j, &pair))
			unmatched_probe += (pair.probe != NULL && pair.build == NULL);
	}
	while (sift_gjoin_next(j, &pair))
		unmatched_build += (pair.probe == NULL && pair.build != NULL);
	SIFT_CHECKF(matched == 2 && unmatched_probe == 3 && unmatched_build == 2,
				"SGJ_FULL counts: matched=%d up=%d ub=%d", matched, unmatched_probe, unmatched_build);
	sift_gjoin_free(j);

	/* SGJ_RIGHT with residual ON filter rejecting even probes -> build row still emits unmatched */
	j = sift_gjoin_create(CurrentMemoryContext, SGJ_RIGHT, (uint64) 64 << 20, 0);
	sift_gjoin_set_filter(j, odd_probe_filter, NULL);
	matched = unmatched_build = 0;
	for (uint32 k = 1; k <= 2; k++)
		sift_gjoin_build(j, &k, sizeof(k), false, &k, sizeof(k));
	sift_gjoin_build_done(j);
	for (uint32 k = 1; k <= 2; k++)
	{
		sift_gjoin_probe(j, &k, sizeof(k), false, &k, sizeof(k));
		while (sift_gjoin_probe_next(j, &pair))
			matched += (pair.probe != NULL && pair.build != NULL);
	}
	while (sift_gjoin_next(j, &pair))
		unmatched_build += (pair.probe == NULL && pair.build != NULL);
	SIFT_CHECKF(matched == 1 && unmatched_build == 1,
				"SGJ_RIGHT residual filter: matched=%d ub=%d", matched, unmatched_build);
	sift_gjoin_free(j);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_row_over_1gb_fails_naming_it();
	test_skewed_bucket_takes_a_cancel();
	test_row_past_4gb_does_not_wrap();
	test_large_work_mem_budget_and_huge_tab();
	test_skew_evict_peak_within_budget();
	test_right_full_and_residual_filter();
	return sift_check_summary();
}
