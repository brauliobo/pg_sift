#ifndef SIFT_AGG_PLAN_CTE_REWRITE_H
#define SIFT_AGG_PLAN_CTE_REWRITE_H

#include "nodes/parsenodes.h"

typedef struct CteRewrites
{
	bool		priced;
	bool		rows;
	bool		scoped;
	bool		keyed;
	bool		left_partials;
} CteRewrites;

extern CteRewrites sift_cte_rewrite(Query *q, int inlined, int scope_keys, bool union_collapsed);

#endif
