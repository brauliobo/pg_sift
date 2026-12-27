#ifndef SIFT_COL_F2_LOOKUP_FFI_H
#define SIFT_COL_F2_LOOKUP_FFI_H

#include "postgres.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rdep.h"
#include "host_pg/ffi_pg.h"
#include "col/f2/derived/derived.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/preagg/am.h"

typedef struct SiftLookupRawHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint16		ncubes;
	uint16		n_raw;
	uint32		dict_off[2];
	uint32		dict_len[2];
	uint32		preagg_off;
	uint32		preagg_len;
} SiftLookupRawHdr;

StaticAssertDecl(sizeof(SiftLookupRawHdr) == 40, "SiftLookupRawHdr must be 40 bytes");

typedef struct SiftLookupRawCubePart
{
	SiftLookupRawHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	const char *pa_sec;
	uint64		pa_len;
} SiftLookupRawCubePart;

struct SiftDerivedListCache;

typedef struct SiftPlanBudget
{
	uint64		cap;
	uint64		spent;
	bool		exhausted;
} SiftPlanBudget;

typedef struct SiftLookupRouteView SiftLookupRouteView;

typedef struct SiftLookupPartImpact
{
	uint32		ngranules;
	uint32		dirty_granules;
	uint32		route_only_granules;
	uint32		kinds;
	bool		stamps_current;
	bool		base_pruned;
	bool		reusable;
} SiftLookupPartImpact;

struct SiftLookupDirtyView;

typedef struct SiftLookupPlanCtx
{
	SiftLookupRouteView *route;
	SiftPlanBudget *budget;
	const struct SiftLookupDirtyView *cert_dirty;
	int			cert_fk;
	bool		cert_all_clean;
	bool		cert_dirty_ready;
	bool		cert_route_exact;
	const uint8 *cert_affected_bm;
	bool		cert_any_moved;
} SiftLookupPlanCtx;

#endif
