/*
 * test/unit/core/maint/backoff_limit.c - boundary tests for maint_backoff_ms (`maint_pg_ffi::core_ops_req`).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f1/page.h"
#include "core/limits.h"

#define BACKOFF_MAX_MS 3600000

extern int64 backoff_ms(const SiftMetaPageData *meta);
extern bool in_backoff(const SiftMetaPageData *meta);

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			sift_maintenance_naptime = 100;

TimestampTz
GetCurrentTimestamp(void)
{
	return 1000000;
}

int
main(void)
{
	SiftMetaPageData meta = {0};

	sift_limit_eff[SIFT_LIM_maint_backoff_ms] = 250;
	meta.flags = 1;				/* 100 << 1 = 200 <= 250 */
	SIFT_CHECKF(backoff_ms(&meta) == 200, "below maint_backoff_ms cap stays uncapped (%lld)", (long long) backoff_ms(&meta));
	meta.flags = 2;				/* 100 << 2 = 400 -> clamped to 250 */
	SIFT_CHECKF(backoff_ms(&meta) == 250, "above maint_backoff_ms clamps to 250 (%lld)", (long long) backoff_ms(&meta));
	meta.maint_requested_at = 1000000 - 249 * 1000;
	SIFT_CHECKF(in_backoff(&meta), "still in backoff at 249ms");
	meta.maint_requested_at = 1000000 - 250 * 1000;
	SIFT_CHECKF(!in_backoff(&meta), "leaves backoff at 250ms limit");
	sift_limit_eff[SIFT_LIM_maint_backoff_ms] = BACKOFF_MAX_MS;
	return sift_check_summary();
}
