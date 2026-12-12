#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/pairmap.c"
#include "col/f2/scope/probe.c"

static void
packed_run(uint32 n)
{
	SiftScopeMemberKey rows[SIFT_PAIR_RUN_ROWS];
	SiftScopePairMap *pm;
	PairPages	p = {0};
	Size		bytes;
	void	   *page;

	for (uint32 i = 0; i < n; i++)
		rows[i] = (SiftScopeMemberKey) {PG_INT64_MIN + i, PG_INT64_MAX - i};
	pm = sift_spm_build(rows, n, true);
	bytes = sift_f2s_pair_bytes(pm);
	page = palloc(bytes);
	p.ref = sift_f2s_pair_share(pm, page);
	p.packed = page;
	SIFT_CHECK(p.ref.packed <= bytes);
	SIFT_CHECK(p.ref.nmembers == n && p.ref.nkeys == n && p.ref.nsingle == n);
	for (uint32 i = 0; i < n; i++)
	{
		Span		span = member_at(&p, i);

		SIFT_CHECK(span.id == rows[i].member && span.first == i && span.end == i + 1);
		SIFT_CHECK(key_at(&p, ordinal_at(&p, span.first)) == rows[i].key);
	}
	pfree(page);
	sift_spm_free(pm);
}

static void
directory(uint32 n)
{
	PairPages	p = {0};
	uint64		pages = 0;

	p.ref.nmembers = n;
	index_layout(&p);
	SIFT_CHECK(p.top < LEVELS);
	SIFT_CHECK(p.count[p.top] <= FANOUT);
	for (int i = 0; i <= p.top; i++)
	{
		SIFT_CHECK(p.base[i] == pages);
		SIFT_CHECK(p.count[i] == n);
		n = ((uint64) n + FANOUT - 1) / FANOUT;
		pages += n;
	}
}

int
main(void)
{
	packed_run(0);
	packed_run(1);
	packed_run(SIFT_PAIR_RUN_ROWS);
	directory(0);
	for (uint64 n = 1; n <= UINT32_MAX; n *= FANOUT)
	{
		directory(n - 1);
		directory(n);
		directory(n + 1);
	}
	directory(UINT32_MAX);
	return sift_check_summary();
}
