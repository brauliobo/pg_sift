/*
 * test/unit/bm25/wbind_export_huge.c - sift_plan_export (bm25/wbind.c) past 1 GB:
 * precomputes exact Size and allocates with MemoryContextAllocHuge instead of StringInfoData.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/wbind.c"

static void
check_export_huge(void *arg)
{
	SiftDirSnapshot dir = {0};
	SiftIndexState st = {.dir = &dir};
	int64		nmhit = (int64) (MaxAllocSize / sizeof(SharedHit)) + 1;
	WbufHit    *mhit = MemoryContextAllocExtended(CurrentMemoryContext, (Size) nmhit * sizeof(WbufHit), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	SiftPlan	plan = {.st = &st, .mcxt = CurrentMemoryContext, .nmhit = nmhit, .mhit = mhit, .nleaves = 0};
	Size		len = 0;
	void	   *out;
	const SharedBind *hdr;

	mhit[0] = (WbufHit) {.key = 42, .score = 1.5f};
	mhit[nmhit - 1] = (WbufHit) {.key = 99, .score = 2.5f};
	out = sift_plan_export(&plan, &len);
	hdr = (const SharedBind *) out;
	SIFT_CHECKF(len > MaxAllocSize, "expected export > MaxAllocSize, got %zu", len);
	SIFT_CHECKF(hdr->nmhit == nmhit, "header nmhit mismatch");
	SIFT_CHECKF(len == sizeof(SharedBind) + sizeof(SiftDirSnapshot) + (Size) nmhit * sizeof(SharedHit),
				"unexpected export length %zu", len);
}

int
main(void)
{
	SIFT_CHECKF(pgshim_try(check_export_huge, NULL), "sift_plan_export huge failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
