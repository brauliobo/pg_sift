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

extern bool sift_plan_budget_charge(SiftPlanBudget *budget, uint64 bytes);

typedef struct SiftLookupRouteView SiftLookupRouteView;

extern const char *sift_lookup_route_validate(const void *sec, uint64 len);
extern const char *sift_lookup_route_validate_header(const void *sec, uint64 len);
extern SiftLookupRouteView *sift_lookup_route_open(Relation index,
												   const SiftDerivedLedger *ledger,
												   const SiftDerivedListBuildView *view,
												   MemoryContext parent_cx,
												   SiftPlanBudget *budget);
extern void sift_lookup_route_close(SiftLookupRouteView *rv);
extern const uint8 *sift_lookup_route_affected(SiftLookupRouteView *rv,
											   const SiftLookupDirtyView *dirty,
											   SiftPlanBudget *budget,
											   bool *exact_out);
extern bool sift_lookup_route_payload_clean(const SiftLookupRouteView *rv,
											const uint8 *affected_bm,
											uint64 payload_id);
extern void sift_lookup_route_finish(Relation index, const SiftPreaggIndexSpec *spec,
									 const SiftDerivedLedger *previous,
									 SiftDerivedBuild *build);

#endif							/* SIFT_F2_LOOKUP_ROUTE_H */
