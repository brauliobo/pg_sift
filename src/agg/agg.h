/*
 * agg/agg.h - what the engines of the aggregation share: the walker pre-test of the passes that rewrite a query
 * before it is planned (core/jsonbuild.c) and the registration of the hybrid scan.
 */
#ifndef SIFT_AGG_H
#define SIFT_AGG_H

#include "catalog/pg_type.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"

/*
 * The passes that rewrite a query before it is planned (core/jsonbuild.c) look for sub-selects, CTE references and calls; a list of constants
 * (`k IN (1, 2, ..)`) holds none, and walking it costs about 570 instructions a key over all of them.
 * SIFT_SKIP_CONST_LIST(n, ret) is the first line of their walkers, after the NULL test.
 */
static inline bool
sift_const_list(Node *n)
{
	if (!IsA(n, ArrayExpr) || ((ArrayExpr *) n)->multidims)
		return false;
	foreach_ptr(Node, e, ((ArrayExpr *) n)->elements)
		if (!IsA(e, Const))
			return false;
	return true;
}

#define SIFT_SKIP_CONST_LIST(n, ret) \
	do { if (sift_const_list(n)) return ret; } while (0)

/* The descent of a walker that counts the levels of sub-selects: into the children of n, with *depth one higher inside a sub-select */
static inline bool
sift_walk_level(Node *n, tree_walker_callback walker, void *cx, int *depth, int flags)
{
	bool		r;

	if (!IsA(n, Query))
		return expression_tree_walker(n, walker, cx);
	(*depth)++;
	r = query_tree_walker((Query *) n, walker, cx, flags);
	(*depth)--;
	return r;
}

/* agg/hybrid/plan.c: registers the path hook of Sift Hybrid Scan, after sift_planner_init: the path competes with the best paths of a scored query */
extern void sift_hybrid_init(void);

/* agg/plan/cte.c: the planner hook that plans the shared CTEs of a statement inline when that runs the aggregate scan for less */
extern void sift_agg_cte_init(void);
/* the parent's order of the scan of a sub-select whose groups leave sorted for it (agg/plan/order.c) */
extern void sift_agg_order_init(void);

#endif							/* SIFT_AGG_H */
