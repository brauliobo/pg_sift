/*
 * agg/two/int.h - what the planner (agg/two/plan.c) and the executor (agg/two/exec.c) of Sift Two-Level Aggregate share: the layout of the plan.
 *
 * CustomScan (scanrelid 0):
 *   custom_plans      = the subquery scan of each arm, whose tuple is the columns of the outer FROM item in order (a cell), then the plan of the spine if there is one
 *   custom_scan_tlist = the keys of the outer aggregate, then its aggregates: the tuple of a group
 *   custom_private    = list_make5(spec, inputs, labels, sort, dims) + id_attno (+ disjoint_arms, arm_id_attnos, stored_arms)
 *     spec            = the packed SiftAggSpec of the outer aggregate: its columns are the inputs (attno i + 1 is input i)
 *     inputs          = the expression of each input over the columns of the FROM item, evaluated for every cell (the Vars name the FROM item; the executor reads them off the cell),
 *                       and over the columns of the spine's tuple (OUTER_VAR)
 *     labels          = a String node for each TWOL_* list, for EXPLAIN
 *     sort            = NIL, or the groups leave in the order of the GROUP BY: of each key its column of the group tuple, sort operator, collation and nulls_first
 *     dims            = NIL, or list_make2(dims_list, post_quals), where each item in dims_list is:
 *                       list_make4(makeInteger(kind), cell_keys, spine_keys, list_make4(ops, colls, null_safe, match_quals))
 *                       (kind: 0 = INNER, 1 = SPINE_LEFT [spine LEFT JOIN arms at the first step], 2 = DIM_LEFT [arms LEFT JOIN dim], 3 = SEMI, 4 = ANTI)
 *     id_attno        = 1-based unique row id attno when narms == 1, else 0
 *     disjoint_arms   = list of outer-group-disjoint arm indexes
 *     arm_id_attnos   = list of 1-based unique row id attno per arm (length narms)
 *     stored_arms     = list of arm indexes the planner priced as TWO_ARM_STORED
 *   plan.qual         = the outer HAVING
 */
#ifndef SIFT_AGG_TWO_INT_H
#define SIFT_AGG_TWO_INT_H

typedef enum TwoDimKind
{
	TWO_DIM_INNER = 0,
	TWO_DIM_SPINE_LEFT = 1,
	TWO_DIM_LEFT = 2,
	TWO_DIM_SEMI = 3,
	TWO_DIM_ANTI = 4
} TwoDimKind;

typedef enum TwoLabel
{
	TWOL_KEYS,					/* the outer keys, in the terms of the first arm */
	TWOL_CELLS,					/* the group expressions of the arms that are neither the row id nor an outer key: the keys of the cells */
	TWOL_AGGS					/* the outer aggregates, by what they read of a cell */
} TwoLabel;

#endif							/* SIFT_AGG_TWO_INT_H */
