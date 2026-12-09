#ifndef SIFT_AGG_PREAGG_SOURCE_H
#define SIFT_AGG_PREAGG_SOURCE_H

#include "col/f2/cache.h"
#include "col/f2/preagg/am.h"

typedef struct SiftPreaggVisibleParts
{
	const SiftPartDesc **clean;
	int         nclean;
	int         nparts;
} SiftPreaggVisibleParts;

extern SiftPreaggVisibleParts sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap,
														   const SiftPlanSnapshot *plan);

typedef struct SiftPreaggStored
{
	Relation index;
	SiftDerivedLedger ledger;
	SiftPreaggGranularity granularity;
	bool guarded;
	bool scanned;
} SiftPreaggStored;

extern bool sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, bool allow_partial);
extern void sift_preagg_stored_close(SiftPreaggStored *stored);
extern const SiftDerivedRecord *sift_preagg_stored_part(const SiftPreaggStored *stored, const SiftPartDesc *desc);
extern void sift_preagg_stored_scan(SiftPreaggStored *stored);

#endif
