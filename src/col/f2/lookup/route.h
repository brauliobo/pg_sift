/*
 * col/f2/lookup/route.h - index-wide reverse routing directory (SEC_LOOKUP_ROUTE)
 * mapping changed lookup entity & composite mapping keys to affected physical payloads.
 */
#ifndef SIFT_F2_LOOKUP_ROUTE_H
#define SIFT_F2_LOOKUP_ROUTE_H

#include "postgres.h"

#include "col/f2/derived/derived.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/preagg/am.h"

typedef struct SiftPlanBudget
{
	uint64		cap;
	uint64		spent;
	bool		exhausted;
} SiftPlanBudget;

typedef struct SiftLookupRouteView SiftLookupRouteView;

extern const char *sift_lookup_route_validate(const void *sec, uint64 len);

#endif							/* SIFT_F2_LOOKUP_ROUTE_H */
