#ifndef SIFT_AGG_PLAN_UNION_COLLAPSE_H
#define SIFT_AGG_PLAN_UNION_COLLAPSE_H

#include "nodes/parsenodes.h"

#define SIFT_UNION_COLLAPSE_MAX_ARMS 16

extern bool sift_agg_union_cte_collapse(Query *parse, List **raising_rels);

#endif
