/*
 * core/maint/refresh.h - the policy of a derived refresh request: the dirty rows it gathered, the trigger that wakes it and the base whose settle it follows.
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
	Oid			base;			/* the base index whose due level 0 settle runs first */
	uint8		flags;			/* SIFT_REFRESH_BUILDING_* */
} SiftRefreshPolicy;

/* A claimed refresh starts over: no dirty rows and no compressed-write trigger */

#endif
