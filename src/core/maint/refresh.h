/*
 * core/maint/refresh.h - the policy of a derived refresh request: the dirty rows it gathered, the trigger that wakes it and the base whose settle it follows.
 */
#ifndef SIFT_CORE_MAINT_REFRESH_H
#define SIFT_CORE_MAINT_REFRESH_H

#include "postgres.h"
#include "datatype/timestamp.h"

#include <float.h>

#define SIFT_REFRESH_BUILDING_FAST	0x01	/* sift_preagg / sift_proj in state=building */
#define SIFT_REFRESH_BUILDING_SCOPE	0x02	/* sift_scope in state=building */

typedef struct SiftRefreshPolicy
{
	uint64		dirty;
	double		trigger;
	int			delay_ms;
	Oid			base;			/* the base index whose due level 0 settle runs first */
	uint8		flags;			/* SIFT_REFRESH_BUILDING_* */
} SiftRefreshPolicy;

/* The earlier finite trigger wins: a later L0-only update (DBL_MAX) or a looser threshold does not postpone a refresh already due sooner */
static inline SiftRefreshPolicy
sift_maint_refresh_merge(SiftRefreshPolicy prev, SiftRefreshPolicy next)
{
	next.dirty += prev.dirty;
	next.flags |= prev.flags;
	if (!OidIsValid(next.base))
		next.base = prev.base;
	if (prev.trigger > 0 && prev.trigger < next.trigger)
		next.trigger = prev.trigger;
	if (next.delay_ms == 0 && next.trigger == 0 && prev.delay_ms > 0)
		next.delay_ms = prev.delay_ms;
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
