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
extern bool sift_agg_plan_uses_derived(const Plan *plan, Oid am);
extern bool sift_agg_plan_uses_derived_oid(const Plan *plan, Oid indexoid);
extern bool sift_has_agg_spec(const CustomScan *cs);
extern const char *sift_agg_plan_arm(const CustomScan *cs);
extern bool sift_agg_plan_top_arm_used(const Plan *p, const char *arm);

#endif
