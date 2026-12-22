#ifndef SIFT_PREAGG_MERGE_LOOKUP_H
#define SIFT_PREAGG_MERGE_LOOKUP_H

#include "col/f2/compact/lineage.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/am.h"

typedef enum SiftMergeLookupState
{
	SIFT_MLU_CLEAN = 0,
	SIFT_MLU_ROUTE_ONLY = 1,
	SIFT_MLU_DIRTY = 2,
	SIFT_MLU_UNUSABLE = 3
} SiftMergeLookupState;

typedef struct SiftMergeLookupPlan
{
	Relation	index;
	const SiftPreaggIndexSpec *spec;
	const SiftDerivedLedger *previous;
	SiftDerivedBuild *build;
	MemoryContext cx;
	SiftDerivedRecord rec;
	SiftPart   *sp;
	SiftDerivedListPart *dlp;
	bool		valid;
	bool		view_ok;
	bool		stamps_current;
} SiftMergeLookupPlan;

/* One entry per source payload; gmap maps each output granule to a payload and its lineage source granule. */
typedef struct SiftMergeLookupSources
{
	int			n;
	const SiftDerivedRecord **recs;
	uint32	   *lineage;
	SiftPart  **parts;
	SiftDerivedListPart **dlps;
	SiftCompactLineageGran *gmap;
} SiftMergeLookupSources;

extern void sift_merge_lookup_plan_begin(SiftMergeLookupPlan *p, Relation index, const SiftPreaggIndexSpec *spec,
										 const SiftDerivedLedger *previous, SiftDerivedBuild *build);
extern void sift_merge_lookup_plan_end(SiftMergeLookupPlan *p);
extern bool sift_merge_lookup_headers_match(const SiftDerivedListPart *a, const SiftDerivedListPart *b);
extern SiftMergeLookupState sift_merge_lookup_check_slot(SiftMergeLookupPlan *p, const SiftDerivedRecord *r, uint32 pslot);
extern SiftCompactLineageGran *sift_merge_lineage_gmap(const SiftCompactLineageView *lin, const SiftDerivedLedger *previous,
													   uint32 ng);
extern bool sift_merge_lookup_part_build(Relation heap, Relation index, const SiftDerivedBase *base,
										 const SiftPreaggIndexSpec *spec, const SiftDerivedSourcePart *src,
										 const SiftPart *base_part, const SiftCompactLineageView *lin,
										 const SiftMergeLookupSources *srcs, const SiftMergeLookupState *gstate, bool all_base_ref,
										 SiftDerivedBuild *build);

struct SiftSpool;
extern const SiftPart *sift_preagg_read_run(Relation index, struct SiftSpool *runs, int ncols, uint64 *rows);

#endif
