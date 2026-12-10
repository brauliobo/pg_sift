/*
 * agg/plan/cte_join_int.h - private types shared between cte_join_order.c and cte_join_pin.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_JOIN_INT_H
#define SIFT_AGG_PLAN_CTE_JOIN_INT_H

#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"

typedef struct ScanOrigin
{
	const RangeTblEntry *rte;
	const CommonTableExpr *cte;
	const Query *cte_owner;
	List	   *cte_ancestors;
	int			id, cte_id;
} ScanOrigin;

struct SiftJoinOrigins
{
	List	   *scans;
	List	   *ctes;
	List	   *queries;
	List	   *stack;
	Bitmapset  *raising_ctes;
	Bitmapset  *nonempty_quiet_ctes;
	Bitmapset  *quiet_lookups;
};

#endif							/* SIFT_AGG_PLAN_CTE_JOIN_INT_H */
