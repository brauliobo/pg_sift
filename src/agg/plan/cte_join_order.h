#ifndef SIFT_AGG_PLAN_CTE_JOIN_ORDER_H
#define SIFT_AGG_PLAN_CTE_JOIN_ORDER_H

#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"

typedef struct SiftJoinOrigins SiftJoinOrigins;

extern SiftJoinOrigins *sift_cte_mark_join_origins(Query *query);
extern void sift_cte_tag_join_inputs(Query *query, const SiftJoinOrigins *origins);
extern void sift_cte_restore_join_origins(PlannedStmt *stmt, const SiftJoinOrigins *origins);
extern bool sift_cte_same_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins);
extern bool sift_cte_swapped_join_order(const PlannedStmt *plain, const PlannedStmt *rewritten, const SiftJoinOrigins *origins);
extern int sift_cte_scan_origin_id(const RangeTblEntry *rte);

#endif
