/*
 * col/f2/lookup/impact.h - shared snapshot-bound, journal-aware lookup dirty-impact planner
 * shared by sift.maintain() and sift.health().
 */
#ifndef SIFT_F2_LOOKUP_IMPACT_H
#define SIFT_F2_LOOKUP_IMPACT_H

#include "postgres.h"

#include "col/f2/derived/derived.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/route.h"
#include "col/f2/preagg/am.h"

typedef enum SiftLookupImpactKind
{
	SIFT_LOOKUP_IMPACT_NONE = 0,
	SIFT_LOOKUP_IMPACT_UNUSED = 1 << 0,
	SIFT_LOOKUP_IMPACT_ENTITY = 1 << 1,
	SIFT_LOOKUP_IMPACT_MAPPING = 1 << 2,
	SIFT_LOOKUP_IMPACT_ROUTE_ONLY = 1 << 3,
	SIFT_LOOKUP_IMPACT_FULL = 1 << 4
} SiftLookupImpactKind;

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

typedef struct SiftLookupPlanner
{
	SiftDerivedListBuildView view;
	struct SiftJournalVerdict *verdict;
	bool		ready;
	bool		owns_locks;
} SiftLookupPlanner;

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

extern void sift_lookup_plan_ctx_init(SiftLookupPlanCtx *lctx, Relation index,
									  const SiftPreaggIndexSpec *spec,
									  const SiftDerivedLedger *ledger,
									  SiftDerivedListBuildView *view,
									  struct SiftJournalVerdict *verdict,
									  MemoryContext cx,
									  SiftPlanBudget *budget);
extern void sift_lookup_plan_ctx_end(SiftLookupPlanCtx *lctx);
extern void sift_lookup_planner_open(Relation index, const SiftListLookupSource *source,
									 bool read_only, SiftLookupPlanner *planner);
extern void sift_lookup_planner_close(SiftLookupPlanner *planner);
extern bool sift_lookup_plan_part(Relation index, const SiftDerivedBase *base,
								  const SiftPreaggIndexSpec *spec,
								  const SiftDerivedSourcePart *source,
								  const SiftDerivedLedger *ledger,
								  SiftDerivedListBuildView *view,
								  struct SiftJournalVerdict *verdict,
								  SiftLookupPlanCtx *lctx,
								  bool stop_on_first_dirty,
								  bool note_stats,
								  uint64 *dirty_bits,
								  SiftLookupPartImpact *impact);
extern const char *sift_lookup_impact_label(uint32 kinds);

#endif							/* SIFT_F2_LOOKUP_IMPACT_H */
