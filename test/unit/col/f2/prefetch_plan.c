/*
 * test/unit/col/f2/prefetch_plan.c - unit test for adaptive small-window prefetch planning (col/f2/prefetch/prefetch.c).
 */
#include "postgres.h"

#include "col/f2/prefetch/prefetch.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

typedef struct MockRange
{
	uint64		off[16];
	uint32		len[16];
	uint32		ng;
} MockRange;

static bool
mock_range(void *ctx, uint32 g, uint64 *off, uint32 *len)
{
	const MockRange *m = ctx;

	if (g >= m->ng)
		return false;
	*off = m->off[g];
	*len = m->len[g];
	return true;
}

int
main(void)
{
	const uint32 page = 8192;
	MockRange	m = {0};
	SiftPfPlan *plan;
	uint64		pages[64];
	uint32		n;

	/* 1-granule point read spanning 2..15 pages stays unprefetched to avoid ReadStream overhead. */
	m.ng = 1;
	m.off[0] = 0;
	m.len[0] = 15 * page;
	{
		const uint32 spans[1][2] = {{0, 1}};

		plan = sift_pf_plan(mock_range, &m, 0, page, spans, 1);
		SIFT_CHECKF(plan == NULL, "single granule with 15 pages must not prefetch");
	}

	/* 1-granule read reaching 16 pages does prefetch. */
	m.len[0] = 16 * page;
	{
		const uint32 spans[1][2] = {{0, 1}};

		plan = sift_pf_plan(mock_range, &m, 0, page, spans, 1);
		SIFT_CHECKF(plan != NULL && plan->total_pages == 16, "single granule with 16 pages must prefetch");
		sift_pf_free(plan);
	}

	/* 2-granule window spanning 2 pages (multi-granule small window) must prefetch. */
	m.ng = 2;
	m.off[0] = 0;
	m.len[0] = page;
	m.off[1] = page;
	m.len[1] = page;
	{
		const uint32 spans[1][2] = {{0, 2}};

		plan = sift_pf_plan(mock_range, &m, 0, page, spans, 1);
		SIFT_CHECKF(plan != NULL && plan->total_pages == 2 && plan->nruns == 1,
					"2-granule 2-page window must plan 1 run of 2 pages");
		n = sift_pf_batch(plan, 64, pages);
		SIFT_CHECKF(n == 2 && pages[0] == 0 && pages[1] == 1, "expected pages [0, 1]");
		SIFT_CHECKF(sift_pf_batch(plan, 64, pages) == 0, "expected end of plan");
		sift_pf_free(plan);
	}

	/* 2 granules sharing the same single page (< SIFT_PF_MIN_PAGES) must not prefetch. */
	m.off[0] = 0;
	m.len[0] = 1000;
	m.off[1] = 1000;
	m.len[1] = 1000;
	{
		const uint32 spans[1][2] = {{0, 2}};

		plan = sift_pf_plan(mock_range, &m, 0, page, spans, 1);
		SIFT_CHECKF(plan == NULL, "1-page total must not prefetch even with 2 granules");
	}

	/* Disjoint routed spans (2 spans, 6 pages with 2-page gap coalescing -> 8 pages, 1 run). */
	m.ng = 4;
	m.off[0] = 0;
	m.len[0] = 3 * page;		/* pages 0..2 */
	m.off[1] = 5 * page;		/* 2-page gap (pages 3, 4) coalesced */
	m.len[1] = 3 * page;		/* pages 5..7 */
	m.off[2] = 20 * page;		/* large gap -> separate run */
	m.len[2] = 2 * page;		/* pages 20..21 */
	{
		const uint32 spans[2][2] = {{0, 2}, {2, 3}};

		plan = sift_pf_plan(mock_range, &m, 0, page, spans, 2);
		SIFT_CHECKF(plan != NULL && plan->total_pages == 10 && plan->nruns == 2,
					"multi-span 10-page window must plan 2 runs of 10 total pages");
		n = sift_pf_batch(plan, 64, pages);
		SIFT_CHECKF(n == 10 && pages[0] == 0 && pages[7] == 7 && pages[8] == 20 && pages[9] == 21,
					"coalesced + disjoint pages mismatch");
		sift_pf_free(plan);
	}

	return 0;
}
