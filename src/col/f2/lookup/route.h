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

#define SIFT_LOOKUP_ROUTE_MAGIC		UINT32_C(0x54524B4C)	/* "LKRT" */
#define SIFT_LOOKUP_ROUTE_VERSION	1

typedef struct SiftLookupRouteHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		npayloads;
	uint32		payloads_off;
	uint32		rdep_off;
	uint32		rdep_len;
	uint64		spec64;
	Oid			entity_relid;
	Oid			entity_jrnl_oid;
	Oid			lookup_relid;
	Oid			lookup_jrnl_oid;
	RelFileLocator entity_rel_loc;
	RelFileLocator entity_jrnl_loc;
	RelFileLocator lookup_rel_loc;
	RelFileLocator lookup_jrnl_loc;
	uint32		view_hash;
	uint32		pad;
} SiftLookupRouteHdr;

StaticAssertDecl(sizeof(SiftLookupRouteHdr) == 104, "SiftLookupRouteHdr must be 104 bytes");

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
