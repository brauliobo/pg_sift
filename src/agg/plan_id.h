#ifndef SIFT_AGG_PLAN_ID_H
#define SIFT_AGG_PLAN_ID_H

#include "nodes/extensible.h"

extern PGDLLIMPORT const CustomPathMethods sift_agg_asof_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_first_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_group_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_join_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_push_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_scope_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_sip_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_stream_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_topn_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_two_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_agg_window_path_methods;

extern bool sift_is_agg_path(const CustomPath *cp);
extern bool sift_is_agg_scan(const CustomScan *cs);
extern bool sift_is_agg_family_scan(const CustomScan *cs);
extern bool sift_is_agg_scan_excl_join_filter(const CustomScan *cs);
extern bool sift_is_scope_scan(const CustomScan *cs);
extern bool sift_agg_proj_sort_uses_derived(const CustomScan *scan);
extern void sift_agg_stmt_collect_derived(const PlannedStmt *ps, List **oids, List **ams);
extern bool sift_has_agg_spec(const CustomScan *cs);
#define SIFT_AGG_ARM_SINGLE		"single"
#define SIFT_AGG_ARM_TOPN		"topn"
#define SIFT_AGG_ARM_TWO_LEVEL	"two_level"

typedef enum SiftAggPlanArm
{
	SIFT_AGG_PLAN_ARM_NONE = 0,
	SIFT_AGG_PLAN_ARM_SINGLE,
	SIFT_AGG_PLAN_ARM_TOPN,
	SIFT_AGG_PLAN_ARM_TWO_LEVEL,
} SiftAggPlanArm;

extern SiftAggPlanArm sift_agg_plan_arm(const CustomScan *cs);
extern SiftAggPlanArm sift_agg_plan_arm_from_name(const char *name);
extern bool sift_agg_plan_top_arm_used(const Plan *p, SiftAggPlanArm arm);

#endif
