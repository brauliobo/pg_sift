#ifndef SIFT_AGG_PLAN_CTE_JOIN_ORDER_H
#define SIFT_AGG_PLAN_CTE_JOIN_ORDER_H

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"

typedef struct SiftJoinOrigins SiftJoinOrigins;

extern SiftJoinOrigins *sift_cte_mark_join_origins(Query *query);
extern void sift_cte_tag_join_inputs(Query *query, const SiftJoinOrigins *origins);
extern void sift_cte_restore_join_origins(PlannedStmt *stmt, const SiftJoinOrigins *origins);
extern bool sift_cte_same_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins);
extern bool sift_cte_swapped_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins);
extern int sift_cte_scan_origin_id(const RangeTblEntry *rte);
extern bool sift_cte_inspect_two_inputs(const PlannedStmt *plain, const SiftJoinOrigins *origins,
										Bitmapset **outer_only, Bitmapset **inner_only);
extern void sift_cte_pin_full_join_push(const PlannedStmt *plain, const SiftJoinOrigins *origins);
extern void sift_cte_pin_full_join_pop(void);
extern bool sift_cte_full_join_swapped_side(const PlannerInfo *root, const RelOptInfo *outerrel, const RelOptInfo *innerrel);

#endif
