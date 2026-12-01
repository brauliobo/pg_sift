/*
 * agg/order/order.h - the rewrite of the first rows of each group asked with a window (agg/order/latest.c) and the rank sort of the plan (agg/order/rank.c)
 */
#ifndef SIFT_AGG_ORDER_ORDER_H
#define SIFT_AGG_ORDER_ORDER_H

#include "nodes/extensible.h"
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"

/* the sub-selects of q whose window a condition of q cuts, as the groups' arrays when apply; whether there is one */
extern int32 sift_agg_topk_limit(Query *sub, bool *unique);
extern Query *sift_agg_grouped_topk(Query *sub, int32 k, bool unique);
extern bool sift_agg_first_value_distinct(Query *q, bool apply);
extern bool sift_agg_window_cut(Query *q, bool apply);

/* Sift Sort hands an input of fewer rows to a tuplesort, and the plan keeps a Sort it expects fewer rows of */
#define SIFT_RANK_MIN_ROWS 1024

/* the Sorts of many rows of a finished plan that runs the aggregate scan, by keys of few distinct values, as Sift Sort nodes */
extern void sift_agg_rank_sorts(PlannedStmt *stmt);
extern PGDLLIMPORT const CustomScanMethods sift_agg_rank_plan_methods;

#endif							/* SIFT_AGG_ORDER_ORDER_H */
