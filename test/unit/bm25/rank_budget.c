/*
 * test/unit/bm25/rank_budget.c - the hits of a ranked search (bm25/rank/search.c) fit work_mem (even past 1 GB when work_mem allows, via huge
 * allocations) or spill to tuplesort when spill_ok is set (including parallel workers and emitter): without spill_ok, ties, deferred ties,
 * sorted hits, and merged parallel results past work_mem fail naming work_mem; with work_mem = 2 GB they succeed past 1 GB. sift_rank_reopen
 * leaves tie mode for the next search, at a K of at least the hits held, unless the hits spill whole.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

static void *test_repalloc(void *p, Size n);
static void *test_repalloc_huge(void *p, Size n);

#define repalloc		test_repalloc
#define repalloc_huge	test_repalloc_huge
#include "bm25/rank/search.c"
#undef repalloc
#undef repalloc_huge

#define MERGED		8192
#define SPILL_HITS	((int64) 1 << 24)
#define SPILL_MEM_KB ((int) (SPILL_HITS * sizeof(SiftHit) / 1024))

int			work_mem;

static int64 spilled;
static int64 spill_read;

/* A grown array is not copied: the tests read none of its hits, and a copy of 1 GB would touch it all */
static void *
test_repalloc(void *p, Size n)
{
	if (!AllocSizeIsValid(n))
		elog(ERROR, "invalid memory alloc request size %zu", n);
	pfree(p);
	return palloc(n);
}

static void *
test_repalloc_huge(void *p, Size n)
{
	pfree(p);
	return palloc_extended(n, MCXT_ALLOC_HUGE);
}

SiftHitSpill *
sift_hitspill_begin(MemoryContext mcxt, int work_mem_kb, bool ordered)
{
	return (SiftHitSpill *) 1;
}

void
sift_hitspill_put(SiftHitSpill *s, SiftKey key, SiftKey root, float4 score)
{
	spilled++;
}

void
sift_hitspill_finish(SiftHitSpill *s)
{
}

bool
sift_hitspill_next_pair(SiftHitSpill *s, SiftKey *key, SiftKey *root, float4 *score)
{
	if (spill_read >= MERGED)
		return false;
	*key = *root = (SiftKey) (spill_read + 1);
	*score = (float4) (MERGED - spill_read);
	spill_read++;
	return true;
}

void
sift_hitspill_end(SiftHitSpill *s)
{
}

void
sift_par_publish(SiftPar *par, const SiftParHit *hits, int64 n)
{
}

bool
sift_par_finish(SiftPar *par)
{
	return true;
}

SiftParHit *
sift_par_collect(SiftPar *par, int64 *n)
{
	SiftParHit *all = palloc_extended(MERGED * sizeof(SiftParHit), MCXT_ALLOC_HUGE);

	for (int64 i = 0; i < MERGED; i++)
		all[i] = (SiftParHit) {i + 1, i + 1, (float4) i};
	*n = MERGED;
	return all;
}

float4
sift_par_theta(const SiftPar *par)
{
	return -INFINITY;
}

bool
sift_par_stream_finish(SiftPar *par, SiftParNextFn next, void *arg)
{
	return true;
}

bool
sift_par_needs_stream(const SiftPar *par, int64 max_hits)
{
	return false;
}

void
sift_par_merge_stream(SiftPar *par, SiftParNextFn self_next, void *self_arg,
					  SiftParEmitFn emit, void *emit_arg)
{
	SiftParHit	buf[64];

	for (int n; self_next && (n = self_next(self_arg, buf, 64)) > 0;)
		for (int i = 0; i < n; i++)
			if (!emit(emit_arg, &buf[i]))
				return;
}

int64
sift_par_units_claimed(const SiftPar *par, int64 nunit)
{
	return 0;
}

typedef struct Ctx
{
	SiftRanker	r;
	SiftPlan	plan;
	SiftTopK	tk;
} Ctx;

/* A full array arr of entries of size elem, one more being past 1 GB once doubled (its pages are never touched) */
static void
fill(void **arr, int64 *n, int64 *cap, Size elem)
{
	*cap = *n = (int64) (MaxAllocSize / elem) / 2 + 1;
	*arr = palloc_extended(*cap * elem, MCXT_ALLOC_HUGE);
}

static void
grow_ties(void *arg)
{
	Ctx		   *c = arg;

	fill((void **) &c->tk.tie, &c->tk.ntie, &c->tk.tiecap, sizeof(SiftHit));
	tie_add(&c->r, &c->tk, 1, 1, 1);
}

static void
grow_lazy(void *arg)
{
	Ctx		   *c = arg;

	fill((void **) &c->tk.lazy, &c->tk.nlazy, &c->tk.lazycap, sizeof(SiftLazyHit));
	tie_defer(&c->r, &c->tk, 1, 1, 0);
}

static void
append_ties(void *arg)
{
	Ctx		   *c = arg;

	c->tk.cap = c->tk.n = MaxAllocSize / sizeof(SiftHit);
	c->tk.hit = palloc_extended(c->tk.cap * sizeof(SiftHit), MCXT_ALLOC_HUGE);
	c->tk.tie = palloc(sizeof(SiftHit));
	c->tk.tie[0] = (SiftHit) {1, 1};
	c->tk.ntie = c->tk.tiecap = 1;
	rank_append_ties(&c->tk);
}

/* A search without a limit whose heap of hits would double to 512 MB: its hits go to the sort outside memory */
static void
spill(void *arg)
{
	Ctx		   *c = arg;

	c->r.spill_ok = true;
	c->tk.k = PG_INT64_MAX;
	c->tk.cap = c->tk.n = SPILL_HITS;
	c->tk.hit = palloc_extended(c->tk.cap * sizeof(SiftHit), MCXT_ALLOC_HUGE);
	SIFT_CHECKF(rank_spill_flush(&c->r, &c->tk) && spilled == SPILL_HITS && c->tk.n == 0, "a heap of %lld hits was not sorted outside memory",
				(long long) SPILL_HITS);
}

static void
merge(void *arg)
{
	Ctx		   *c = arg;

	c->r.hit = palloc(sizeof(SiftHit));
	c->r.hitcap = 1;
	rank_merge_shared(&c->r);
}

static void
merge_spill(void *arg)
{
	Ctx		   *c = arg;

	c->r.spill_ok = true;
	c->r.spill = (SiftHitSpill *) 1;
	c->r.nhit = MERGED;
	rank_merge_shared(&c->r);
	SIFT_CHECKF(spilled == c->r.nhit && c->r.spill != NULL, "merged hits past work_mem did not spill");
}

typedef struct Case
{
	const char *what;
	void		(*fn) (void *);
	int			work_mem_kb;
	int64		K;
	bool		ties;
	bool		fails;
} Case;

static const Case cases[] = {
	{"ties past 1 GB within work_mem", grow_ties, MAX_KILOBYTES, PG_INT64_MAX, true, false},
	{"deferred ties past 1 GB within work_mem", grow_lazy, MAX_KILOBYTES, PG_INT64_MAX, true, false},
	{"sorted hits with their ties past 1 GB within work_mem", append_ties, MAX_KILOBYTES, PG_INT64_MAX, true, false},
	{"ties past tight work_mem without spill", grow_ties, 32, PG_INT64_MAX, true, true},
	{"hits without a limit past work_mem/2 spill", spill, SPILL_MEM_KB, PG_INT64_MAX, false, false},
	{"a merged result within work_mem", merge, 32, 16, false, false},
	{"a merged result past work_mem without spill", merge, 32, MERGED, false, true},
	{"a merged result with ties past work_mem without spill", merge, 32, MERGED / 2, true, true},
	{"a spilled worker and emitter past work_mem", merge_spill, 32, MERGED, false, false},
};

static void
check_reopen(void)
{
	SiftRanker	r = {.ties = true,.complete = true,.K = 5,.nhit = 8};
	SiftRanker	spilling = {.ties = true,.complete = true,.K = 5,.nhit = 8,.spill_all = true};

	sift_rank_reopen(&r);
	SIFT_CHECKF(!sift_rank_tied(&r) && !r.complete && r.K == 8, "a reopened ranker searches again without ties, at K %lld", (long long) r.K);
	r.K = 20;
	sift_rank_reopen(&r);
	SIFT_CHECKF(r.K == 20, "a ranker out of tie mode is left as it is");
	sift_rank_reopen(&spilling);
	SIFT_CHECKF(sift_rank_tied(&spilling) && spilling.complete, "a ranker that spills every hit stays in tie mode");
}

int
main(void)
{
	check_reopen();
	for (int i = 0; i < lengthof(cases); i++)
	{
		const Case *t = &cases[i];
		Ctx			c = {0};
		bool		ok;

		c.plan.mcxt = CurrentMemoryContext;
		c.r.plan = &c.plan;
		c.r.par = (SiftPar *) 1;
		c.r.K = t->K;
		c.r.ties = t->ties;
		work_mem = t->work_mem_kb;
		spilled = 0;
		spill_read = 0;
		ok = pgshim_try(t->fn, &c);
		SIFT_CHECKF(ok != t->fails, "%s: %s", t->what, ok ? "did not fail" : pgshim_errmsg);
		SIFT_CHECKF(ok || pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "%s: failed without naming the limit: %s", t->what, pgshim_errmsg);
		pgshim_reset();
	}
	return sift_check_summary();
}
