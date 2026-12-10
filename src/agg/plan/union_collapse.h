#ifndef SIFT_AGG_PLAN_UNION_COLLAPSE_H
#define SIFT_AGG_PLAN_UNION_COLLAPSE_H

#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"

extern bool sift_agg_union_cte_collapse(Query *parse, List **raising_rels, bool *exact_safe);
extern bool sift_agg_union_scans_safe(const PlannedStmt *stmt, const List *relations, bool baseline);

#endif
