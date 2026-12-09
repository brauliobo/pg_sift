#ifndef SIFT_AGG_PLAN_CTE_SCOPE_H
#define SIFT_AGG_PLAN_CTE_SCOPE_H

#include "nodes/parsenodes.h"

struct HTAB;

#define CTE_MAX_COPIES 32

typedef enum CteDimension
{
	CTE_DIMENSION_NONE,
	CTE_DIMENSION_PLAIN,
	CTE_DIMENSION_UNION
} CteDimension;

extern bool sift_cte_scope_key(const CommonTableExpr *cte, const Query *owner, Query *top, const List *safe_queries, struct HTAB *folded_cache);
extern CteDimension sift_cte_dimension_candidate(const CommonTableExpr *cte, Query *top);
extern CteDimension sift_cte_quiet_dimension(const CommonTableExpr *cte, Query *top, const Query *owner, const List *safe_queries, struct HTAB *folded_cache);

#endif
