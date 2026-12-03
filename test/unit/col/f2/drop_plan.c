/*
 * test/unit/col/f2/drop_plan.c - the plan of sift.drop_parts_before (col/f2/drop/plan.c): a partition whose column deltas patched the time column drops nothing, and a part an earlier cutoff
 * flagged expired loses the flag, since its time bounds no longer hold.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/ttl.c"
#include "col/f2/drop/plan.c"

enum { CUTOFF = 1000 };

static SiftPartDesc
part_of(uint64 gen, int64 time_max, bool flagged)
{
	SiftPartDesc d = {.part_gen = gen,.flags = SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME(0),.ext_flags = flagged ? SIFT_PART_EXT_EXPIRED : 0,.nrows = 10};

	d.time_min[0] = 1;
	d.time_max[0] = time_max;
	return d;
}

static void
test_a_time_dirty_partition_unmarks_its_expired_parts(void)
{
	SiftPartDesc parts[3] = {part_of(1, CUTOFF - 1, true), part_of(2, CUTOFF - 1, false), part_of(3, CUTOFF + 5, false)};
	FullTransactionId horizon = FullTransactionIdFromU64(100);
	SiftDropResult tally = {0};
	SiftTtlPlan *plan = sift_drop_plan(parts, 3, 0, CUTOFF, horizon, true, &tally);

	SIFT_CHECKF(plan->ndrop == 0 && plan->nmark == 0, "a time dirty partition drops and marks nothing (%d, %d)", plan->ndrop, plan->nmark);
	SIFT_CHECKF(plan->nunmark == 1 && plan->unmark_gens[0] == 1, "the part an earlier cutoff flagged loses the flag (%d)", plan->nunmark);
	sift_ttl_plan_free(plan);
	plan = sift_drop_plan(parts, 3, 0, CUTOFF, horizon, false, &tally);
	SIFT_CHECKF(plan->ndrop == 2 && plan->nunmark == 0, "a clean partition drops its expired parts (%d, %d)", plan->ndrop, plan->nunmark);
	sift_ttl_plan_free(plan);
}

int
main(void)
{
	pgshim_reset();
	test_a_time_dirty_partition_unmarks_its_expired_parts();
	return sift_check_summary();
}
