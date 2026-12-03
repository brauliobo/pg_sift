/*
 * col/f2/agg/proj/sort_limit.h - the rows LIMIT and OFFSET ask a Sift Projection Scan for together: as far as the plan knows them, and when each scan begins (a rescan has the parameters of the
 * outer row). 0 for LIMIT 0; -1 when the statement is bounded by neither or by a value no int holds.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_SORT_LIMIT_H
#define SIFT_COL_F2_AGG_PROJ_SORT_LIMIT_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"

/* A LIMIT or OFFSET that is the same for every row: a constant or a parameter, evaluated when the statement runs */
extern bool sift_agg_sort_bound_fixed(const Node *e);

/* The constants of the query, guess for a LIMIT of a parameter */
extern int	sift_agg_sort_plan_limit(PlannerInfo *root, const Query *q, int64 guess);

/* The values of the expressions in econtext; offset_expr is never NULL (a constant 0 when the statement has none) */
extern int	sift_agg_sort_exec_limit(Node *limit_expr, Node *offset_expr, ExprContext *econtext);

#endif							/* SIFT_COL_F2_AGG_PROJ_SORT_LIMIT_H */
