#ifndef SIFT_AGG_PLAN_PREAGG_AM_H
#define SIFT_AGG_PLAN_PREAGG_AM_H

#include "agg/engine.h"
#include "nodes/pathnodes.h"

struct SiftAggAggPrice;

/* the price of reading the spec from a summary of base: scan, the price of the scan of base (agg/cost/card.h; NULL for a table or partitions) */
extern double sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec, const struct SiftAggAggPrice *scan,
									 double groups, double input_rows, Path *path, double *scale_out);
extern bool sift_agg_preagg_has_elem_distinct(RelOptInfo *rel);
extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
											 const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
									 SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);

#endif
