/*
 * col/f2/store/ops_proj.c - SiftProjOps of format major 2: the planner path of a sorted projection.
 */
#include "postgres.h"

#include "col/f2/store/ops_int.h"
#include "col/f2/agg/proj/sort_plan.h"

const SiftProjOps sift_f2_proj_ops = {
	.sort_offered = sift_agg_proj_sort_offered
};
