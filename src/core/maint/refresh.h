/*
 * core/maint/refresh.h - the policy of a derived refresh request: the dirty rows it gathered and the trigger that wakes it.
 */
#ifndef SIFT_CORE_MAINT_REFRESH_H
#define SIFT_CORE_MAINT_REFRESH_H

#include "postgres.h"
#include "datatype/timestamp.h"

#include <float.h>

typedef struct SiftRefreshPolicy
{
	uint64		dirty;
	double		trigger;
	int			delay_ms;
} SiftRefreshPolicy;

/* Preserve a finite compressed-write trigger when an L0-only update (DBL_MAX) coalesces after it. */
static inline SiftRefreshPolicy
sift_maint_refresh_merge(SiftRefreshPolicy prev, SiftRefreshPolicy next)
{
	next.dirty += prev.dirty;
	if (next.trigger == DBL_MAX && prev.trigger > 0 && prev.trigger < DBL_MAX)
		next.trigger = prev.trigger;
	return next;
}

/* A claimed refresh starts over: no dirty rows and no compressed-write trigger */
static inline SiftRefreshPolicy
sift_maint_refresh_claimed(SiftRefreshPolicy p)
{
	p.dirty = 0;
	p.trigger = DBL_MAX;
	return p;
}

static inline bool
sift_maint_refresh_ready(SiftRefreshPolicy p)
{
	return p.dirty >= p.trigger;
}

static inline TimestampTz
sift_maint_refresh_debounce(SiftRefreshPolicy p, TimestampTz now)
{
	return sift_maint_refresh_ready(p) || p.delay_ms == 0 ? 0 : now + (int64) p.delay_ms * 1000;
}

#endif
