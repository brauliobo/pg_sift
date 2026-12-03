/*
 * test/unit/col/f2/proj/sort_limit.c - the rows LIMIT and OFFSET ask a Sift Projection Scan for (col/f2/agg/proj/sort_limit.c): LIMIT 0 reads none, and a sum past the integers bounds nothing.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

#include "col/f2/agg/proj/sort_limit.c"

static void
test_limit_and_offset_add_without_overflow(void)
{
	static const struct
	{
		int64		n,
					off;
		int			rows;
	}			cases[] = {{0, 0, 0}, {0, PG_INT64_MAX, 0}, {10, 5, 15}, {INT_MAX, 0, INT_MAX}, {INT_MAX, 1, -1}, {PG_INT64_MAX, 5, -1},
	{5, PG_INT64_MAX - 1, -1}, {PG_INT64_MAX, PG_INT64_MAX, -1}, {-1, 0, -1}, {3, -1, -1}};

	for (int i = 0; i < lengthof(cases); i++)
		SIFT_CHECKF(limit_rows(cases[i].n, cases[i].off) == cases[i].rows, "LIMIT %lld OFFSET %lld asks for %d rows, not %d", (long long) cases[i].n,
					(long long) cases[i].off, cases[i].rows, limit_rows(cases[i].n, cases[i].off));
}

int
main(void)
{
	test_limit_and_offset_add_without_overflow();
	return sift_check_summary();
}
