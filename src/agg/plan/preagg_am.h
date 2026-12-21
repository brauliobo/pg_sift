#ifndef SIFT_AGG_PLAN_PREAGG_AM_H
#define SIFT_AGG_PLAN_PREAGG_AM_H

#include "agg/engine.h"
#include "nodes/pathnodes.h"

struct SiftAggAggPrice;

/* What a scan answered from a derived preaggregate pays before its first row: the open of the derived index, and that of the base (open_cost) for a selective scan */
extern Cost sift_agg_preagg_open_cost(const RelOptInfo *rel, Cost open_cost);
/* the price of reading the spec from a summary of base: scan, the price of the scan of base (agg/cost/card.h; NULL for a table or partitions) */
extern double sift_agg_price_preagg(PlannerInfo *root, RelOptInfo *rel, Oid base, SiftAggSpec *spec, const struct SiftAggAggPrice *scan,
									 double groups, double input_rows, Path *path, double *scale_out);
extern bool sift_agg_preagg_has_elem_distinct(RelOptInfo *rel);
extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
											 const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
									 SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);

#endif
