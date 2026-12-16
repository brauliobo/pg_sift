#ifndef SIFT_AGG_PLAN_PREAGG_AM_H
#define SIFT_AGG_PLAN_PREAGG_AM_H

#include "agg/engine.h"
#include "nodes/pathnodes.h"

extern double sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec,
									 double groups, double input_rows, Path *path);
extern bool sift_agg_preagg_has_elem_distinct(RelOptInfo *rel);

#endif
