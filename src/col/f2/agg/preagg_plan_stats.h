#ifndef SIFT_COL_F2_AGG_PREAGG_PLAN_STATS_H
#define SIFT_COL_F2_AGG_PREAGG_PLAN_STATS_H

#ifdef SIFT_TESTING
typedef struct PreaggLookupPlanStats
{
	int64		lookup_rel_walks;
	int64		lookup_rel_nodes;
	int64		lookup_rel_hits;
	int64		cand_loads;
	int64		cand_hits;
} PreaggLookupPlanStats;

extern PreaggLookupPlanStats sift_preagg_lookup_plan_stats;
#endif

#endif
